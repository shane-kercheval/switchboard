//! Account quotas from `agy usage --json`, without starting a turn.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::subprocess::{
    BoundedFailure, BoundedOutput, VERSION_PROBE_TIMEOUT, fetch_resolved_version,
    parse_cli_version, resolve_binary, resolved_command, run_bounded,
};

/// On Unix, the version probe and usage command share this budget, before
/// process-group teardown or a bounded stdout drain.
pub const ACCOUNT_USAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// The vendor groups and buckets, without the command envelope.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AntigravityAccountUsage {
    pub groups: Vec<Value>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AccountUsageError {
    #[error("agy could not be resolved")]
    BinaryNotFound,
    #[error("agy --version could not report a readable version")]
    VersionUnavailable,
    #[error("agy usage requires version 1.5.22 or newer")]
    UnsupportedVersion,
    #[error("agy --version exceeded its deadline")]
    VersionTimedOut,
    #[error("agy usage could not start")]
    UsageNotStarted,
    #[error("agy usage exceeded its deadline")]
    UsageTimedOut,
    #[error("agy usage exited unsuccessfully")]
    UsageFailed,
    #[error("agy usage stdout exceeded the capture limit")]
    OutputOverCap,
    #[error("agy usage did not return a complete JSON response")]
    InvalidOutput,
    #[error("agy usage returned no groups array")]
    MissingGroups,
    #[error("the agy account read task did not finish")]
    TaskFailed,
}

impl AccountUsageError {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::BinaryNotFound => "binary-not-found",
            Self::VersionUnavailable => "version-unavailable",
            Self::UnsupportedVersion => "unsupported-version",
            Self::VersionTimedOut => "version-timeout",
            Self::UsageNotStarted => "usage-not-started",
            Self::UsageTimedOut => "usage-timeout",
            Self::UsageFailed => "usage-failed",
            Self::OutputOverCap => "output-over-cap",
            Self::InvalidOutput => "invalid-output",
            Self::MissingGroups => "missing-groups",
            Self::TaskFailed => "task-failed",
        }
    }
}

/// The CLI response before extracting the groups.
pub struct UsageResponse(Value);

impl UsageResponse {
    #[must_use]
    pub const fn raw(&self) -> &Value {
        &self.0
    }

    pub fn into_usage(mut self) -> Result<AntigravityAccountUsage, AccountUsageError> {
        let groups = self
            .0
            .pointer_mut("/command/data/groups")
            .and_then(|value| value.as_array_mut())
            .ok_or(AccountUsageError::MissingGroups)?;
        Ok(AntigravityAccountUsage {
            groups: std::mem::take(groups),
        })
    }
}

/// Dropping the wait leaves the blocking task to finish reaping its own child.
pub async fn read_usage_response(
    binary: &Path,
    timeout: Duration,
) -> Result<UsageResponse, AccountUsageError> {
    let binary = binary.to_owned();
    tokio::task::spawn_blocking(move || read_usage_response_blocking(&binary, timeout))
        .await
        .map_err(|_| AccountUsageError::TaskFailed)?
}

fn read_usage_response_blocking(
    binary: &Path,
    timeout: Duration,
) -> Result<UsageResponse, AccountUsageError> {
    let deadline = Instant::now() + timeout;
    let resolved = resolve_binary(binary).map_err(|_| AccountUsageError::BinaryNotFound)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(AccountUsageError::VersionTimedOut);
    }

    let version = fetch_resolved_version(&resolved, None, remaining.min(VERSION_PROBE_TIMEOUT))
        .map_err(|failure| match failure {
            BoundedFailure::TimedOut => AccountUsageError::VersionTimedOut,
            BoundedFailure::Spawn(_) | BoundedFailure::Cancelled => {
                AccountUsageError::VersionUnavailable
            }
        })?;
    let version = version
        .as_deref()
        .and_then(parse_cli_version)
        .as_deref()
        .and_then(numeric_version)
        .ok_or(AccountUsageError::VersionUnavailable)?;
    if version < (1, 5, 22) {
        return Err(AccountUsageError::UnsupportedVersion);
    }

    let mut command = resolved_command(&resolved);
    command.args(["usage", "--json"]);
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(AccountUsageError::UsageTimedOut);
    }
    let output = run_bounded(command, remaining).map_err(|failure| match failure {
        BoundedFailure::Spawn(_) => AccountUsageError::UsageNotStarted,
        BoundedFailure::TimedOut | BoundedFailure::Cancelled => AccountUsageError::UsageTimedOut,
    })?;
    parse_response(&output)
}

fn numeric_version(version: &str) -> Option<(u32, u32, u32)> {
    let (major, rest) = version.split_once('.')?;
    let (minor, patch) = rest.split_once('.')?;
    Some((
        major.parse().ok()?,
        minor.parse().ok()?,
        patch.parse().ok()?,
    ))
}

fn parse_response(output: &BoundedOutput) -> Result<UsageResponse, AccountUsageError> {
    if output.success == Some(false) {
        return Err(AccountUsageError::UsageFailed);
    }
    if output.exceeded_cap {
        return Err(AccountUsageError::OutputOverCap);
    }
    if !output.reached_eof {
        return Err(AccountUsageError::InvalidOutput);
    }
    serde_json::from_slice(&output.stdout)
        .map(UsageResponse)
        .map_err(|_| AccountUsageError::InvalidOutput)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_exit_status_still_requires_complete_json_and_an_array() {
        let read = |stdout: &[u8]| {
            parse_response(&BoundedOutput {
                stdout: stdout.to_vec(),
                reached_eof: true,
                exceeded_cap: false,
                success: None,
            })
            .and_then(UsageResponse::into_usage)
        };
        let usage =
            read(br#"{"command":{"data":{"groups":[{"buckets":[],"new_field":true}]}}}"#).unwrap();
        assert_eq!(usage.groups[0]["new_field"], true);
        assert!(matches!(read(b"{"), Err(AccountUsageError::InvalidOutput)));
        assert!(matches!(
            read(br#"{"command":{"data":{"groups":{}}}}"#),
            Err(AccountUsageError::MissingGroups)
        ));
    }

    #[cfg(unix)]
    mod fake_cli {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;

        use tempfile::TempDir;

        use super::*;

        struct FakeCli {
            dir: TempDir,
            binary: PathBuf,
        }

        impl FakeCli {
            fn new() -> Self {
                let dir = TempDir::new().unwrap();
                let binary = dir.path().join("fake-agy");
                fs::write(
                    &binary,
                    r#"#!/bin/sh
root=$(/usr/bin/dirname "$0")
printf '%s\n' "$*" >> "$root/args"
if read -r line; then exit 3; fi
case "$*" in
    --version) /bin/cat "$root/version";;
    'usage --json')
        printf '%s' "$PATH" > "$root/usage-path"
        pwd -P > "$root/usage-cwd"
        printf '%s\n' '{"command":{"data":{"groups":[]}}}';;
    *) exit 2;;
esac
"#,
                )
                .unwrap();
                fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
                Self { dir, binary }
            }

            fn version(&self, text: &str) {
                fs::write(self.dir.path().join("version"), text).unwrap();
            }

            fn read(&self, name: &str) -> String {
                fs::read_to_string(self.dir.path().join(name)).unwrap()
            }
        }

        #[test]
        fn version_precedes_every_usage_read_and_gates_the_subcommand_numerically() {
            let cli = FakeCli::new();
            assert!(
                read_usage_response_blocking(
                    &cli.dir.path().join("missing"),
                    ACCOUNT_USAGE_TIMEOUT
                )
                .is_err()
            );
            assert!(!cli.dir.path().join("args").exists());

            for version in [
                "not a version",
                "1.5",
                "1.5.9",
                "1.5.21",
                "1.5.22",
                "1.10.0",
            ] {
                cli.version(version);
                let result = read_usage_response_blocking(&cli.binary, ACCOUNT_USAGE_TIMEOUT);
                assert_eq!(
                    result.is_ok(),
                    matches!(version, "1.5.22" | "1.10.0"),
                    "unexpected result for version {version}",
                );
            }
            assert_eq!(
                cli.read("args"),
                "\
--version\n--version\n--version\n--version\n--version\nusage --json\n--version\nusage --json\n"
            );
            let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
            assert_eq!(Path::new(cli.read("usage-cwd").trim_end()), cwd);
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn usage_runs_with_the_resolved_path() {
            let _serial = crate::subprocess::serialized_path_cache_test();
            let _ = crate::subprocess::await_capture(crate::subprocess::capture_attempt_budget());
            let expected = crate::subprocess::resolved_path();
            let cli = FakeCli::new();
            cli.version("1.5.22");
            assert!(read_usage_response_blocking(&cli.binary, ACCOUNT_USAGE_TIMEOUT).is_ok());
            assert!(
                cli.read("usage-path") == expected,
                "usage inherited the wrong PATH"
            );
        }
    }
}
