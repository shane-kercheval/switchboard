//! Fixture binary used by integration tests in place of the real `codex` CLI.
//!
//! Usage (mirrors how `CodexAdapter` invokes codex):
//!
//!   `fake_codex` exec [-C . resume] [flags…] -- [<session-id>] <fixture-path-as-prompt>
//!
//! **Asymmetry with `fake_claude`.** `fake_claude` interprets the value after
//! `-p` as the fixture path because the real claude CLI takes the prompt as
//! `-p <prompt>`. Codex's CLI takes the prompt as the **last positional
//! argument** (`codex exec [-C . resume] --json … -- [<id>] "<prompt>"`); the
//! fake binary mirrors that shape by taking the LAST argv entry as the
//! fixture path. Documented asymmetry is fine — both fakes interpret "what
//! the real CLI calls the prompt arg" as the fixture path; the real CLIs
//! just disagree about where that arg lives.
//!
//! **`app-server` mode needs no separate branch.** The account usage read
//! (`codex::account_usage`) invokes `codex app-server` and speaks JSON-RPC over
//! the pipes; a fake for it only has to emit a recorded response stream, which
//! is what this binary already does. `fake_codex app-server <fixture-path>`
//! lands the fixture in the last-argv slot and replays it — the same mechanism,
//! not a special case. Since the real call passes no fixture argument, tests
//! point it at a tiny `sh` shim that appends one (see
//! `tests/codex_account_usage.rs`); a `$FAKE_CODEX_…` environment variable
//! would have to be set process-wide, which is neither parallel-safe nor
//! `unsafe`-free in edition 2024. The reader matches on JSON-RPC id, so it does
//! not care that this binary never reads the requests it is "answering."
//!
//! **The promptless fork works the same way.** `codex exec … fork <parent>`
//! passes no prompt either, so its tests use the same shim, and the fixture
//! lands after the parent id (`tests/codex_fork.rs`).
//!
//! Each non-empty, non-comment line of the fixture is written to stdout
//! verbatim.
//!
//! Special comment lines in the fixture (processed, never forwarded to stdout):
//!   `// exit:<N>` — exit with code N instead of 0; stops line processing.
//!   `// stderr:<message>` — write message to stderr before streaming begins.
//!   `// stderr_raw:<message>` — write message to stderr exactly as given, with
//!     no `fake_codex: ` prefix, for a matcher that reads a line from its start.
//!   `// stderr_partial:<message>` — same, but with NO trailing newline, so a
//!     line-oriented reader cannot surface it until the pipe reaches EOF.
//!   `// read_stdin` — read stdin to EOF before streaming. The adapter must
//!     spawn the child with `Stdio::null()` for stdin so this returns
//!     immediately; without it, the test would deadlock waiting for input.
//!   `// stdin_lines_to:<count>:<path>` — read `count` lines from stdin, write
//!     them to `path`, then carry on. For `app-server` mode, whose client keeps
//!     stdin open until it is done, so reading to EOF would never return. The
//!     compaction tests use it to check the requests the adapter wrote.
//!   `// pgid_to:<path>` — write the child's own process-group id (decimal
//!     ASCII, single line) to the given path before streaming. Tests use
//!     this to assert the adapter put us in our own process group.
//!   `// spawn_child_holding_stderr` (unix only) — fork a child process
//!     that inherits the parent's stderr FD and sleeps indefinitely.
//!     Simulates Codex's two-process tree (Node parent + Rust child) so
//!     tests can verify the adapter uses `killpg` to clean up the whole
//!     group; with plain `kill` on the parent PID, the forked child would
//!     keep the stderr pipe open and the adapter's stderr-drain task would
//!     hang on EOF that never arrives.
//!   `// spawn_sigterm_immune_child_holding_stderr` (unix only) — like the
//!     above, but the child ignores SIGTERM and dies only on SIGKILL. Models
//!     the case where the parent exits on SIGTERM but a descendant survives it
//!     holding the stderr pipe — exercising `terminate_then_kill`'s
//!     unconditional final group SIGKILL (without which the stderr drain hangs).
//!   `// spawn_child_holding_only_stderr` (unix only) — fork a child that
//!     inherits stderr but **not** stdout, and sleeps indefinitely. Models a
//!     helper the harness leaves running after it exits on its own: stdout
//!     reaches EOF when the parent exits, so the reader finishes normally,
//!     while the child keeps the stderr pipe open. The promptless fork's tests
//!     use it to check that a normal exit still sweeps the process group.
//!   `// argv_to:<path>` — write every argument after the binary name to the
//!     given path, one per line. Tests use it to check the flags the adapter
//!     passed, such as the `-c` overrides that turn an MCP server off.
//!   `// write_file:<path>` — create an empty file at the given path, and any
//!     missing parent directories. The promptless fork test uses it to stand
//!     in for the rollout Codex writes (`tests/codex_fork.rs`), so the code
//!     under test finds a session file exactly where the fixture put it.
//!   `// hang` — flush lines emitted so far, then sleep indefinitely (never
//!     exit on our own), leaving the adapter's read parked so a cancellation
//!     test can fire the token. Combine with `// spawn_child_holding_stderr`
//!     to verify `killpg` reaps the whole tree on cancel. Stays killable.
//!
//! A fixed "`fake_codex`: done" line is always written to stderr so tests can
//! verify the stderr drain path handles output without deadlocking.

use std::io::{self, BufRead, Read, Write};
use std::process;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Last argv entry is the prompt slot — interpret as the fixture path.
    // (env::args()[0] is the binary name; we want index >= 1.)
    let fixture_path = match args.last() {
        Some(p) if args.len() >= 2 => p.clone(),
        _ => {
            eprintln!("fake_codex: expected at least one positional arg (fixture path)");
            process::exit(1);
        }
    };

    let file = std::fs::File::open(&fixture_path).unwrap_or_else(|e| {
        eprintln!("fake_codex: cannot open fixture {fixture_path}: {e}");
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
            writeln!(err, "fake_codex: {}", msg.trim()).ok();
            continue;
        }

        if let Some(msg) = line.strip_prefix("// stderr_raw:") {
            writeln!(err, "{msg}").ok();
            continue;
        }

        // Unterminated, deliberately: no trailing newline. A line reader holds
        // a final partial line until EOF, so this models the canonical wedged
        // process — a half-written diagnostic and then a stall — whose only
        // output is unreachable until the pipe closes.
        if let Some(msg) = line.strip_prefix("// stderr_partial:") {
            write!(err, "fake_codex: {}", msg.trim()).ok();
            err.flush().ok();
            continue;
        }

        if line.trim() == "// read_stdin" {
            let mut sink = String::new();
            io::stdin().lock().read_to_string(&mut sink).ok();
            continue;
        }

        if let Some(rest) = line.strip_prefix("// stdin_lines_to:") {
            let (count, path) = rest.split_once(':').unwrap_or(("0", rest));
            let count: usize = count.trim().parse().unwrap_or(0);
            let mut received = String::new();
            let stdin = io::stdin();
            let mut stdin = stdin.lock();
            for _ in 0..count {
                if stdin.read_line(&mut received).unwrap_or(0) == 0 {
                    break;
                }
            }
            std::fs::write(path.trim(), received).ok();
            continue;
        }

        if spawn_directive(line.trim()) {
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

        if let Some(path) = line.strip_prefix("// argv_to:") {
            std::fs::write(path.trim(), args[1..].join("\n")).ok();
            continue;
        }

        if let Some(path) = line.strip_prefix("// write_file:") {
            let path = std::path::Path::new(path.trim());
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::File::create(path).ok();
            continue;
        }

        if line.trim() == "// hang" {
            // Park indefinitely with stdout open so the adapter's read stays
            // blocked — the cancellation test fires the token, and the
            // adapter's `killpg` must tear us down (plus any `// spawn_child…`
            // process in our group). Stays killable.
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

    writeln!(err, "fake_codex: done").ok();

    process::exit(exit_code);
}

/// Run one of the `// spawn_…` directives, returning whether `directive` was
/// one. Each starts a long-lived process in this process's group, standing in
/// for a helper the real CLI might leave behind (see the module doc).
fn spawn_directive(directive: &str) -> bool {
    match directive {
        "// spawn_child_holding_stderr" => {
            #[cfg(unix)]
            {
                // Spawn `sleep` as a long-running child. By default
                // std::process::Command inherits the parent's stdio, so
                // the sleep child holds an FD to fake_codex's stderr
                // pipe — exactly the "Rust child keeps the pipe alive
                // after the Node parent dies" pattern in real Codex.
                // The child inherits fake_codex's process group (set by
                // the adapter's `process_group(0)` at spawn), so
                // killpg(fake_codex_pid) reaches both. Plain
                // kill(fake_codex_pid) would only reach the parent and
                // leave the sleep child holding the pipe — exactly the
                // hang we're testing against.
                //
                // We don't track the child handle: if the adapter's
                // killpg works, the kernel reaps it; if it doesn't, the
                // test fails loudly with a timeout. No reason to clean
                // up explicitly.
                let _ = std::process::Command::new("sleep").arg("3600").spawn();
            }
            #[cfg(not(unix))]
            {
                // No-op on non-unix; process groups aren't a thing.
            }
        }
        "// spawn_sigterm_immune_child_holding_stderr" => {
            #[cfg(unix)]
            {
                // Like `spawn_child_holding_stderr`, but the child **ignores
                // SIGTERM** (`trap "" TERM`) and only dies on SIGKILL. This is
                // the case `terminate_then_kill` must handle: when the parent
                // (fake_codex) exits on SIGTERM but a descendant survives it
                // while holding the inherited stderr pipe, waiting on the
                // parent alone is not enough — the helper's unconditional final
                // `killpg(SIGKILL)` is what reaps this child. Without that
                // sweep, the adapter's stderr drain blocks forever.
                let _ = std::process::Command::new("sh")
                    .arg("-c")
                    .arg("trap '' TERM; while :; do sleep 1; done")
                    .spawn();
            }
            #[cfg(not(unix))]
            {
                // No-op on non-unix; process groups aren't a thing.
            }
        }
        "// spawn_child_holding_only_stderr" => {
            #[cfg(unix)]
            {
                // Same group as this process (set by the caller's
                // `process_group(0)`), so only a group-wide signal reaches it.
                let _ = std::process::Command::new("sleep")
                    .arg("3600")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .spawn();
            }
        }
        _ => return false,
    }
    true
}
