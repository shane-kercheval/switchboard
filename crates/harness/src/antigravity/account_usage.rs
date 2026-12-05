//! Account quotas from `agy usage --json`, without starting a turn.

use std::path::Path;
use std::process::Command;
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
    #[error("agy --version could not start: {0}")]
    VersionNotStarted(String),
    #[error("agy usage requires version 1.5.22 or newer, found {major}.{minor}.{patch}")]
    UnsupportedVersion { major: u32, minor: u32, patch: u32 },
    #[error("agy --version exceeded its deadline")]
    VersionTimedOut,
    #[error("agy usage could not start: {0}")]
    UsageNotStarted(String),
    #[error("agy usage exceeded its deadline")]
    UsageTimedOut,
    #[error("agy usage exited unsuccessfully")]
    UsageFailed,
    #[error("agy usage stdout exceeded the capture limit")]
    OutputOverCap,
    #[error("agy usage stdout did not reach EOF")]
    StdoutIncomplete,
    #[error("agy usage returned invalid JSON ({category:?} at line {line}, column {column})")]
    InvalidOutput {
        category: serde_json::error::Category,
        line: usize,
        column: usize,
    },
    #[error("agy usage returned no groups array")]
    MissingGroups,
    #[error("the agy account read task did not finish")]
    TaskFailed,
}

impl AccountUsageError {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::BinaryNotFound => "binary-not-found",
            Self::VersionUnavailable | Self::VersionNotStarted(_) => "version-unavailable",
            Self::UnsupportedVersion { .. } => "unsupported-version",
            Self::VersionTimedOut => "version-timeout",
            Self::UsageNotStarted(_) => "usage-not-started",
            Self::UsageTimedOut => "usage-timeout",
            Self::UsageFailed => "usage-failed",
            Self::OutputOverCap => "output-over-cap",
            Self::StdoutIncomplete => "stdout-incomplete",
            Self::InvalidOutput { .. } => "invalid-output",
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
    tokio::task::spawn_blocking(move || {
        read_usage_response_blocking(&binary, timeout, Instant::now, run_bounded)
    })
    .await
    .map_err(|_| AccountUsageError::TaskFailed)?
}

fn read_usage_response_blocking(
    binary: &Path,
    timeout: Duration,
    now: impl Fn() -> Instant,
    mut run: impl FnMut(Command, Duration) -> Result<BoundedOutput, BoundedFailure>,
) -> Result<UsageResponse, AccountUsageError> {
    let deadline = now() + timeout;
    let resolved = resolve_binary(binary).map_err(|_| AccountUsageError::BinaryNotFound)?;
    let remaining = deadline.saturating_duration_since(now());
    if remaining.is_zero() {
        return Err(AccountUsageError::VersionTimedOut);
    }

    let version = fetch_resolved_version(
        &resolved,
        None,
        remaining.min(VERSION_PROBE_TIMEOUT),
        &mut run,
    )
    .map_err(|failure| match failure {
        BoundedFailure::TimedOut => AccountUsageError::VersionTimedOut,
        BoundedFailure::Spawn(reason) => AccountUsageError::VersionNotStarted(reason),
        BoundedFailure::Cancelled => AccountUsageError::VersionUnavailable,
    })?;
    let version = version
        .as_deref()
        .and_then(parse_cli_version)
        .as_deref()
        .and_then(numeric_version)
        .ok_or(AccountUsageError::VersionUnavailable)?;
    if version < (1, 5, 22) {
        let (major, minor, patch) = version;
        return Err(AccountUsageError::UnsupportedVersion {
            major,
            minor,
            patch,
        });
    }

    let mut command = resolved_command(&resolved);
    command.args(["usage", "--json"]);
    let remaining = deadline.saturating_duration_since(now());
    if remaining.is_zero() {
        return Err(AccountUsageError::UsageTimedOut);
    }
    let output = run(command, remaining).map_err(|failure| match failure {
        BoundedFailure::Spawn(reason) => AccountUsageError::UsageNotStarted(reason),
        BoundedFailure::TimedOut | BoundedFailure::Cancelled => AccountUsageError::UsageTimedOut,
    })?;
    parse_response(&output)
}

fn numeric_version(version: &str) -> Option<(u32, u32, u32)> {
    let (major, rest) = version.split_once('.')?;
    let (minor, patch) = rest.split_once('.')?;
    let patch_len = patch.bytes().take_while(u8::is_ascii_digit).count();
    Some((
        major.parse().ok()?,
        minor.parse().ok()?,
        patch[..patch_len].parse().ok()?,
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
        return Err(AccountUsageError::StdoutIncomplete);
    }
    serde_json::from_slice(&output.stdout)
        .map(UsageResponse)
        .map_err(|error| AccountUsageError::InvalidOutput {
            category: error.classify(),
            line: error.line(),
            column: error.column(),
        })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn the_version_probe_spends_part_of_the_usage_deadline() {
        #[cfg(target_os = "macos")]
        let _serial = crate::subprocess::serialized_path_cache_test();
        let now = Cell::new(Instant::now());
        let mut calls = Vec::new();
        let result = read_usage_response_blocking(
            std::env::current_dir().unwrap().join("fake-agy").as_path(),
            ACCOUNT_USAGE_TIMEOUT,
            || now.get(),
            |command, timeout| {
                let args = command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap().to_owned())
                    .collect::<Vec<_>>();
                let stdout = if args == ["--version"] {
                    now.set(now.get() + Duration::from_secs(7));
                    b"1.5.22".as_slice()
                } else {
                    br#"{"command":{"data":{"groups":[]}}}"#.as_slice()
                };
                calls.push((args.join(" "), timeout));
                Ok(BoundedOutput {
                    stdout: stdout.to_vec(),
                    success: Some(true),
                    reached_eof: true,
                    exceeded_cap: false,
                })
            },
        );
        assert!(result.is_ok());
        assert_eq!(
            calls,
            [
                ("--version".to_owned(), Duration::from_secs(10)),
                ("usage --json".to_owned(), Duration::from_secs(23)),
            ],
        );
    }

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
        assert!(matches!(
            read(b"{"),
            Err(AccountUsageError::InvalidOutput { .. })
        ));
        assert!(matches!(
            read(br#"{"command":{"data":{"groups":{}}}}"#),
            Err(AccountUsageError::MissingGroups)
        ));
    }

    #[test]
    fn a_valid_json_prefix_without_eof_has_its_own_failure() {
        let output = BoundedOutput {
            stdout: br#"{"command":{"data":{"groups":[]}}}"#.to_vec(),
            reached_eof: false,
            exceeded_cap: false,
            success: Some(true),
        };
        let error = parse_response(&output).err().expect("incomplete stdout");
        assert_eq!(error.kind(), "stdout-incomplete");
    }

    #[test]
    fn a_json_failure_reports_the_location_without_echoing_the_output() {
        let output = BoundedOutput {
            stdout: b"{\n!not-json}".to_vec(),
            reached_eof: true,
            exceeded_cap: false,
            success: Some(true),
        };
        let error = parse_response(&output).err().expect("invalid JSON");
        assert_eq!(error.kind(), "invalid-output");
        let reason = error.to_string();
        assert!(reason.contains("Syntax") && reason.contains("line 2, column 1"));
        assert!(!reason.contains("not-json"));
    }

    #[cfg(unix)]
    mod fake_cli {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;

        use tempfile::TempDir;

        use super::*;

        fn read_cli(binary: &Path) -> Result<UsageResponse, AccountUsageError> {
            read_usage_response_blocking(binary, ACCOUNT_USAGE_TIMEOUT, Instant::now, run_bounded)
        }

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
            #[cfg(target_os = "macos")]
            let _serial = crate::subprocess::serialized_path_cache_test();
            let cli = FakeCli::new();
            let missing = Path::new(cli.dir.path().file_name().unwrap());
            assert!(matches!(
                read_cli(missing),
                Err(AccountUsageError::BinaryNotFound)
            ));

            let mut expected_args = String::new();
            for (version, supported) in [
                ("not a version", false),
                ("1.5", false),
                ("1.x.22", false),
                ("1.5.x", false),
                ("1.5.9", false),
                ("1.5.21+build.1", false),
                ("1.5.22", true),
                ("1.5.22-rc.1", true),
                ("1.5.23-rc.1", true),
                ("1.5.24+build.1", true),
                ("1.10.0", true),
            ] {
                cli.version(version);
                let result = read_cli(&cli.binary);
                assert_eq!(
                    result.is_ok(),
                    supported,
                    "unexpected result for version {version}"
                );
                expected_args.push_str("--version\n");
                if supported {
                    expected_args.push_str("usage --json\n");
                }
                assert_eq!(cli.read("args"), expected_args);
            }
            let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
            assert_eq!(Path::new(cli.read("usage-cwd").trim_end()), cwd);
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn usage_runs_with_the_resolved_path() {
            let cli = FakeCli::new();
            cli.version("1.5.22");
            let sentinel = cli.dir.path().join("resolved-path-only");
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            assert!(!std::env::split_paths(&inherited).any(|part| part == sentinel));
            let expected = std::env::join_paths(
                std::iter::once(sentinel).chain(std::env::split_paths(&inherited)),
            )
            .unwrap()
            .into_string()
            .unwrap();
            crate::subprocess::with_resolved_path_for_test(expected.clone(), || {
                assert!(read_cli(&cli.binary).is_ok());
                assert!(
                    cli.read("usage-path") == expected,
                    "usage inherited the wrong PATH"
                );
            });
        }

        #[test]
        fn a_failed_version_spawn_reports_the_os_reason() {
            #[cfg(target_os = "macos")]
            let _serial = crate::subprocess::serialized_path_cache_test();
            let cli = FakeCli::new();
            let missing = cli.dir.path().join("missing");
            let error = read_cli(&missing).err().expect("version spawn failed");
            assert_eq!(error.kind(), "version-unavailable");
            assert!(
                matches!(&error, AccountUsageError::VersionNotStarted(reason) if !reason.is_empty())
            );
        }

        #[test]
        fn a_failed_usage_spawn_reports_the_os_reason() {
            #[cfg(target_os = "macos")]
            let _serial = crate::subprocess::serialized_path_cache_test();
            let cli = FakeCli::new();
            cli.version("1.5.22");
            let os_reason = std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string();
            let error = read_usage_response_blocking(
                &cli.binary,
                ACCOUNT_USAGE_TIMEOUT,
                Instant::now,
                |command, timeout| {
                    if command.get_args().eq(["usage", "--json"]) {
                        Err(BoundedFailure::Spawn(os_reason.clone()))
                    } else {
                        run_bounded(command, timeout)
                    }
                },
            )
            .err()
            .expect("usage spawn failed");
            assert_eq!(error.kind(), "usage-not-started");
            assert!(
                matches!(&error, AccountUsageError::UsageNotStarted(reason) if *reason == os_reason)
            );
        }
    }
}
