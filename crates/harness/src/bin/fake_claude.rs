//! Fixture binary used by integration tests in place of the real `claude` CLI.
//!
//! Usage (mirrors how `ClaudeCodeAdapter` invokes claude):
//!
//!   `fake_claude` -p [flags…] -- <fixture-path>
//!
//! The adapter passes the prompt as the LAST argv entry (a positional after the
//! `--` end-of-options separator, so a leading-dash prompt isn't misparsed). The
//! fake binary mirrors that by treating the last arg as a path to a JSONL
//! fixture file. The production adapter prefixes slash-leading model input with
//! one transport-only space, so the fake strips that exact prefix before opening
//! its absolute fixture path. Each non-empty, non-comment line is written to
//! stdout verbatim.
//!
//! Special comment lines in the fixture (processed, never forwarded to stdout):
//!   `// exit:<N>` — exit with code N instead of 0; stops line processing.
//!   `// stderr:<message>` — write message to stderr before streaming begins.
//!   `// read_stdin` — read stdin to EOF before streaming. The adapter must
//!     spawn the child with `Stdio::null()` for stdin so this returns
//!     immediately; without it, the test would deadlock waiting for input.
//!   `// pgid_to:<path>` — write the child's own process-group id (decimal
//!     ASCII, single line) to the given path before streaming. Tests use
//!     this to assert the adapter put us in our own process group.
//!   `// argv_to:<path>` — write every argument after the binary name to the
//!     given path, one per line. Tests use it to check the flags the adapter
//!     passed. Same directive as `fake_codex`'s.
//!   `// home_to:<path>` — write the child's `HOME` environment variable
//!     (single line; empty when unset) to the given path. Tests use this to
//!     assert the adapter ran us under the home it resolved the session file
//!     under.
//!   `// spawn_child_holding_stderr` (unix only) — start a child process that
//!     inherits this process's stdio and process group and sleeps
//!     indefinitely. Models a CLI that starts a helper: a teardown that kills
//!     only the spawned process leaves this child running, so a whole-group
//!     check catches it (`tests/common`). Same directive as `fake_codex`'s.
//!   `// hang` — flush any lines emitted so far, then sleep indefinitely
//!     (never exit on our own). Leaves the adapter's stdout read parked, so a
//!     cancellation test can fire the token mid-stream (or, if `// hang` is the
//!     first directive, pre-first-output) and assert the adapter kills us. The
//!     process stays killable (a sleeping thread dies on SIGTERM/SIGKILL).
//!
//! A fixed "`fake_claude`: done" line is always written to stderr so tests can
//! verify the stderr drain path handles output without deadlocking.

use std::io::{self, BufRead, Read, Write};
use std::process;

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // The adapter passes the prompt (here, the fixture path) as the LAST argv
    // entry, after a `--` separator. Mirror that by reading the last arg.
    let fixture_path = match args.last() {
        Some(p) if args.len() >= 2 => p
            .strip_prefix(" /")
            .map_or_else(|| p.to_owned(), |path| format!("/{path}")),
        _ => {
            eprintln!("fake_claude: expected fixture path as the last argument");
            process::exit(1);
        }
    };

    let file = std::fs::File::open(&fixture_path).unwrap_or_else(|e| {
        eprintln!("fake_claude: cannot open fixture {fixture_path}: {e}");
        process::exit(1);
    });

    let reader = io::BufReader::new(file);
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let stderr = io::stderr();
    let mut err = stderr.lock();

    let mut exit_code: i32 = 0;

    for line in reader.lines() {
        let line = line.unwrap_or_default();

        if let Some(rest) = line.strip_prefix("// exit:") {
            exit_code = rest.trim().parse().unwrap_or(1);
            break;
        }

        if let Some(msg) = line.strip_prefix("// stderr:") {
            writeln!(err, "fake_claude: {}", msg.trim()).ok();
            continue;
        }

        if line.trim() == "// read_stdin" {
            // Drain stdin to EOF before continuing. If the adapter forgot to
            // close the child's stdin (i.e., didn't set Stdio::null()), this
            // blocks forever — exactly the deadlock the stdin-EOF test guards.
            let mut sink = String::new();
            io::stdin().lock().read_to_string(&mut sink).ok();
            continue;
        }

        if let Some(path) = line.strip_prefix("// argv_to:") {
            std::fs::write(path.trim(), args[1..].join("\n")).ok();
            continue;
        }

        if let Some(path) = line.strip_prefix("// home_to:") {
            if let Ok(mut f) = std::fs::File::create(path.trim()) {
                let _ = writeln!(f, "{}", std::env::var("HOME").unwrap_or_default());
            }
            continue;
        }

        if let Some(path) = line.strip_prefix("// pgid_to:") {
            #[cfg(unix)]
            {
                let pgid = nix::unistd::getpgrp();
                if let Ok(mut f) = std::fs::File::create(path.trim()) {
                    let _ = writeln!(f, "{pgid}");
                }
            }
            #[cfg(not(unix))]
            {
                let _ = path;
            }
            continue;
        }

        if line.trim() == "// spawn_child_holding_stderr" {
            // Not tracked: the adapter's group kill reaps it, and if that kill
            // regresses the test's whole-group check fails.
            #[cfg(unix)]
            let _ = std::process::Command::new("sleep").arg("3600").spawn();
            continue;
        }

        if line.trim() == "// hang" {
            // Park indefinitely with stdout still open, so the adapter's read
            // stays blocked. Only an external signal (the adapter's cancel
            // kill) ends us. Loop so we never return on our own.
            out.flush().ok();
            loop {
                std::thread::park();
            }
        }

        if line.trim().is_empty() {
            continue;
        }

        writeln!(out, "{line}").ok();
        out.flush().ok();
    }

    // Always write at least one stderr line so tests can verify the drain path.
    writeln!(err, "fake_claude: done").ok();

    process::exit(exit_code);
}
