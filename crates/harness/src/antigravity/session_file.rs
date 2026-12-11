//! Hydration: reconstruct an Antigravity conversation's prior turns from its
//! preferred full transcript (or compact fallback) into the normalized
//! [`LoadedTranscript`] the UI consumes for every harness.
//!
//! Antigravity is **single-file-per-conversation**: a resume appends to the
//! same transcript pair (the conversation UUID lives in the directory name),
//! so hydration reads one representation — there is no split-source
//! per-resume file fan-out to merge. The conversation UUID comes from the per-agent
//! sidecar (server-assigned, never `AgentRecord.session_id`, which is always
//! `None` for Antigravity).
//!
//! Like the live tail, hydration reads the reply text and model from planner
//! records. The reopened session summary keeps the first settings announcement.

use std::collections::VecDeque;
use std::path::Path;

use chrono::{DateTime, Utc};
use switchboard_core::AgentId;
use uuid::Uuid;

use crate::events::{ContentKind, SessionInventory, SkillEntry, TurnId};
use crate::transcript::{
    LoadTranscriptError, LoadedTranscript, ParseWarning, SessionMetaInfo, Turn, TurnItem,
    TurnStatus, merge_meta_with_loaders,
};

use super::parser::TranscriptRecord;
use super::{TurnModel, paths, user_request_body};

/// Load an Antigravity conversation's transcript into a [`LoadedTranscript`].
///
/// `conversation_id` comes from the agent's registry locator
/// (`SessionLocator::Uuid`) — Antigravity agents register with
/// `session_locator: None`, since the UUID is assigned server-side and captured
/// post-dispatch. Pass `None` for an agent that has **never dispatched** (no
/// locator yet): the result has empty turns but still carries the
/// loader-derived MCP / skills registries, so the sidebar populates the moment
/// the agent is selected — matching Codex's never-dispatched path.
///
/// **Missing-transcript case** (conversation exists only as encrypted
/// protobuf, or the locator points at a path that no longer exists): returns
/// `Ok` with empty turns and loader-derived meta, plus a single debug log —
/// degrading display, never blocking project open. Only an I/O error on a file
/// that *does* exist raises [`LoadTranscriptError`].
///
/// `cwd` is the agent's bound working directory. The skills loader uses it to
/// include the project's `.agents/skills` directory.
pub fn load_antigravity_transcript(
    home_dir: &Path,
    cwd: &Path,
    conversation_id: Option<Uuid>,
    agent_id: AgentId,
) -> Result<LoadedTranscript, LoadTranscriptError> {
    // Display-only registries, loaded once and layered onto whatever turns
    // (if any) the transcript yields.
    let mcp_servers = Some(super::config::load_mcp_servers(home_dir, cwd));
    let skills = Some(
        super::skills::load_skills(home_dir, cwd)
            .into_iter()
            .map(SkillEntry::from_name)
            .collect(),
    );

    let Some(conversation_id) = conversation_id else {
        return Ok(LoadedTranscript {
            meta: Some(merge_meta_with_loaders(None, mcp_servers, skills)),
            ..LoadedTranscript::default()
        });
    };

    let path = paths::preferred_transcript_path(home_dir, conversation_id);
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(
                %conversation_id,
                path = %path.display(),
                "antigravity: transcript file absent; hydrating empty (encrypted-only conversation or rotated path)"
            );
            return Ok(LoadedTranscript {
                meta: Some(merge_meta_with_loaders(None, mcp_servers, skills)),
                ..LoadedTranscript::default()
            });
        }
        Err(e) => return Err(LoadTranscriptError::Io { path, source: e }),
    };

    let mut transcript = if paths::is_full_transcript_path(&path) {
        parse_antigravity_transcript_content_with_encoding(
            &content,
            agent_id,
            super::facets::ArgumentEncoding::Native,
        )
    } else {
        parse_antigravity_transcript_content(&content, agent_id)
    };
    // Layer the registries onto the parsed model — the same two-source merge
    // the other loaders use.
    transcript.meta = Some(merge_meta_with_loaders(
        transcript.meta.take(),
        mcp_servers,
        skills,
    ));
    Ok(transcript)
}

/// Parse compact `transcript.jsonl` content into a [`LoadedTranscript`] (no FS access).
/// Exposed `pub(crate)` so unit tests drive the reconstructor without staging a
/// temp file.
pub(crate) fn parse_antigravity_transcript_content(
    content: &str,
    agent_id: AgentId,
) -> LoadedTranscript {
    parse_antigravity_transcript_content_with_encoding(
        content,
        agent_id,
        super::facets::ArgumentEncoding::CompactJsonStrings,
    )
}

fn parse_antigravity_transcript_content_with_encoding(
    content: &str,
    agent_id: AgentId,
    encoding: super::facets::ArgumentEncoding,
) -> LoadedTranscript {
    let mut recon = Reconstruction::new(agent_id, encoding);
    // Parse only complete (newline-terminated) lines. A trailing line with no
    // newline is an incomplete final write (a truncated file); it is dropped
    // without a warning, mirroring the live tail's partial-line handling.
    let complete = match content.rfind('\n') {
        Some(idx) => &content[..=idx],
        None => "",
    };
    for (idx, line) in complete.lines().enumerate() {
        let line_number = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<TranscriptRecord>(line) {
            Ok(rec) => recon.ingest(line_number, &rec, line),
            Err(e) => recon.warn(line_number, format!("malformed JSON: {e}")),
        }
    }
    recon.finalize()
}

/// In-progress reconstruction. Walks records in file order, opening an agent
/// turn lazily on the first `MODEL` record after a `USER_INPUT` and closing it
/// on the next `USER_INPUT` (or at EOF).
struct Reconstruction {
    agent_id: AgentId,
    argument_encoding: super::facets::ArgumentEncoding,
    turns: Vec<Turn>,
    first_model: Option<String>,
    turn_model: TurnModel,
    current: Option<AgentBuilder>,
    warnings: Vec<ParseWarning>,
    /// Carried forward so a record missing `created_at` inherits the previous
    /// record's timestamp rather than the wall clock — keeping reconstruction
    /// deterministic (the project's test rule forbids wall-clock dependence).
    /// Seeds at the Unix epoch (chrono's `DateTime::<Utc>::default()`).
    last_ts: DateTime<Utc>,
}

struct AgentBuilder {
    turn_id: TurnId,
    agent_id: AgentId,
    started_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    items: Vec<TurnItem>,
    /// `Tool` entries awaiting their result record, each carrying the step the
    /// result must land on.
    ///
    /// Antigravity result records carry no tool id, so identity comes from the
    /// **step number**, not arrival order: a call at `call_index` inside the
    /// planner record at `planner_step` is answered at
    /// `planner_step + 1 + call_index`. **Do not reintroduce FIFO pairing.**
    /// It was the original rule and it was wrong in two ways — agy writes no
    /// record at all for a rejected tool, so the *next* tool's result was
    /// handed to the silent one, and file order is not guaranteed. Both
    /// produced silent identity swaps (one tool's output rendered under
    /// another's name), which is why matching is exact and unmatched entries
    /// are closed with an authored line rather than paired to whatever arrived.
    pending_tools: VecDeque<PendingToolStart>,
    /// Result records can appear before the planner record that names the tool
    /// call. Buffer them until their expected step is claimed, so reload
    /// follows the same exact-step pairing as the live transcript tail.
    pending_tool_results: VecDeque<PendingToolResult>,
    saw_terminal: bool,
    canceled_reply: bool,
    failed: bool,
}

struct PendingToolResult {
    line_number: usize,
    step_index: i64,
    output: String,
    failure: super::parser::ResultFailure,
    completed_at: DateTime<Utc>,
}

struct PendingToolStart {
    item_idx: usize,
    /// See `parser::PendingToolStart::expected_result_step`.
    expected_result_step: i64,
}

impl AgentBuilder {
    fn new(agent_id: AgentId, started_at: DateTime<Utc>) -> Self {
        Self {
            turn_id: Uuid::now_v7(),
            agent_id,
            started_at,
            last_seen_at: started_at,
            ended_at: None,
            items: Vec::new(),
            pending_tools: VecDeque::new(),
            pending_tool_results: VecDeque::new(),
            saw_terminal: false,
            canceled_reply: false,
            failed: false,
        }
    }
}

impl Reconstruction {
    fn new(agent_id: AgentId, argument_encoding: super::facets::ArgumentEncoding) -> Self {
        Self {
            agent_id,
            argument_encoding,
            turns: Vec::new(),
            current: None,
            first_model: None,
            turn_model: TurnModel::default(),
            warnings: Vec::new(),
            last_ts: DateTime::<Utc>::default(),
        }
    }

    fn warn(&mut self, line_number: usize, reason: impl Into<String>) {
        self.warnings.push(ParseWarning {
            line_number,
            reason: reason.into(),
        });
    }

    /// Parse a record's timestamp leniently: an absent OR unparseable
    /// `created_at` carries the prior record's timestamp forward rather than
    /// dropping the record. A present-but-bad value also warns, so
    /// timestamp-format drift surfaces instead of silently degrading. Mirrors
    /// Codex's `parse_from_rfc3339(...).ok()` handling.
    fn resolve_timestamp(&mut self, line_number: usize, rec: &TranscriptRecord) -> DateTime<Utc> {
        let Some(raw) = rec.created_at.as_deref() else {
            return self.last_ts;
        };
        if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
            return dt.with_timezone(&Utc);
        }
        self.warn(
            line_number,
            format!("invalid created_at timestamp {raw:?}; carried prior timestamp forward"),
        );
        self.last_ts
    }

    #[allow(clippy::too_many_lines)]
    fn ingest(&mut self, line_number: usize, rec: &TranscriptRecord, line: &str) {
        let ts = self.resolve_timestamp(line_number, rec);
        self.last_ts = ts;

        if rec.record_type == "USER_INPUT" {
            // A new user prompt closes the prior agent turn and opens a fresh
            // user turn. Boundary is the record type, not `step_index`
            // arithmetic (indices are non-contiguous — internal steps elided).
            self.close_current();
            self.turn_model.observe(rec, line);
            if self.first_model.is_none() {
                self.first_model = self
                    .turn_model
                    .announced
                    .as_ref()
                    .map(|(model, _)| model.clone());
            }
            let text = rec
                .content
                .as_deref()
                .and_then(user_request_body)
                .map(str::to_owned)
                .or_else(|| rec.content.clone())
                .unwrap_or_default();
            self.turns.push(Turn::User {
                turn_id: Uuid::now_v7(),
                agent_id: self.agent_id,
                started_at: ts,
                text,
                source: crate::transcript::UserPromptSource::Unknown,
            });
            return;
        }
        self.turn_model.observe(rec, line);

        // Most non-MODEL internal steps carry no user-visible content. Invalid
        // tool calls are the exception: Antigravity records their completion
        // as SYSTEM / ERROR_MESSAGE rather than a MODEL tool-result record.
        if rec.source != "MODEL" && !rec.is_tool_result() {
            return;
        }

        let agent_id = self.agent_id;
        let mut builder = self
            .current
            .take()
            .unwrap_or_else(|| AgentBuilder::new(agent_id, ts));
        builder.started_at = builder.started_at.min(ts);
        builder.last_seen_at = builder.last_seen_at.max(ts);

        if let Some(thinking) = &rec.thinking
            && !thinking.trim().is_empty()
        {
            builder.items.push(TurnItem::Text {
                kind: ContentKind::Thinking,
                text: thinking.clone(),
            });
        }

        if rec.is_planner_response() {
            if let Some(calls) = &rec.tool_calls {
                for (call_index, call) in calls.iter().enumerate() {
                    let tool_use_id = format!("{}:{}:{}", rec.step_index, call_index, call.name);
                    let idx = builder.items.len();
                    let expected = super::parser::expected_result_step(rec.step_index, call_index);
                    let result = take_result_for_step(&mut builder.pending_tool_results, expected);
                    let (kind, facet) = super::facets::classify_antigravity_tool_with_encoding(
                        &call.name,
                        &call.args,
                        self.argument_encoding,
                    );
                    builder.items.push(TurnItem::Tool {
                        tool_use_id,
                        kind,
                        facet,
                        name: call.name.clone(),
                        input: call.args.clone(),
                        output: result.as_ref().map(|r| r.output.clone()),
                        is_error: result.as_ref().map(|r| r.failure.is_error_for(&call.name)),
                        warnings: Vec::new(),
                        started_at: ts,
                        completed_at: result.as_ref().map(|r| r.completed_at),
                    });
                    if result.is_none() {
                        builder.pending_tools.push_back(PendingToolStart {
                            item_idx: idx,
                            expected_result_step: expected,
                        });
                    }
                }
            }
            let terminal = rec.is_terminal_answer();
            let status = rec.status.as_deref();
            if terminal {
                if let Some(content) = &rec.content {
                    builder.items.push(TurnItem::Text {
                        kind: ContentKind::Text,
                        text: content.clone(),
                    });
                }
                builder.saw_terminal = true;
            }
            match status {
                Some("FAILED") => builder.failed = true,
                Some("CANCELED" | "INTERRUPTED") => builder.canceled_reply = true,
                Some("DONE") | None if terminal => builder.canceled_reply = false,
                _ => {}
            }
            if terminal || matches!(status, Some("FAILED" | "CANCELED" | "INTERRUPTED")) {
                builder.ended_at = Some(builder.ended_at.map_or(ts, |ended| ended.max(ts)));
            }
        } else if rec.is_tool_result() {
            let failure = rec.tool_result_failure();
            let output = rec.tool_result_output();
            // Exact-step attribution, mirroring the live parser — see
            // `parser::PendingToolStart::expected_result_step` for the captures
            // behind it. The arrival-order rule this replaces handed a result to
            // whichever call was oldest, which silently swapped identities as
            // soon as any call produced no record (agy writes nothing for a
            // rejected tool): the rejected call absorbed the *next* tool's
            // output and rendered as a success.
            if let Some(index) = builder
                .pending_tools
                .iter()
                .position(|pending| pending.expected_result_step == rec.step_index)
            {
                let pending = builder
                    .pending_tools
                    .remove(index)
                    .expect("index from position");
                if let Some(TurnItem::Tool {
                    name,
                    output: out,
                    is_error: err,
                    completed_at: cat,
                    ..
                }) = builder.items.get_mut(pending.item_idx)
                {
                    *out = Some(output);
                    *err = Some(failure.is_error_for(name));
                    *cat = Some(ts);
                }
            } else {
                builder.pending_tool_results.push_back(PendingToolResult {
                    line_number,
                    step_index: rec.step_index,
                    output,
                    failure,
                    completed_at: ts,
                });
            }
        }
        self.current = Some(builder);
    }

    /// A completed answer clears an earlier cancellation, but not a planner
    /// failure. A turn without a terminal answer reopens as incomplete.
    fn close_current(&mut self) {
        let Some(mut b) = self.current.take() else {
            return;
        };
        for result in &b.pending_tool_results {
            self.warn(
                result.line_number,
                format!(
                    "tool result (step {}) had no matching tool call",
                    result.step_index
                ),
            );
        }
        // Close every tool that never got a result. Mirrors the live path's
        // turn-end close-out, and is what stops a reopened project from showing
        // a tool spinning forever: a call still running when the turn is
        // stopped gets no result on disk (harness-behavior.md §1.5), and agy
        // 1.1.19 wrote none for a call it rejected. Any error reported for such
        // a call existed only on the live control stream, so this states what
        // disk can support and shares the live path's wording via one constant
        // rather than a second copy.
        // The instant this turn closed. Bound once and reused for both the
        // orphaned tools below and the `Turn::Agent` stamp further down, so the
        // two are identical by construction rather than by two expressions that
        // happen to agree.
        let turn_ended_at = b
            .ended_at
            .map_or(b.last_seen_at, |ended| ended.max(b.last_seen_at));
        for pending in b.pending_tools.drain(..) {
            if let Some(TurnItem::Tool {
                output,
                is_error,
                completed_at,
                ..
            }) = b.items.get_mut(pending.item_idx)
            {
                *output = Some(super::parser::MISSING_TOOL_RESULT_OUTPUT.to_owned());
                *is_error = Some(true);
                // Closed when the turn closed, matching the live path's
                // turn-end close-out. Stamping the tool's own start instead
                // would report a zero-duration tool that finished before tools
                // which actually ran after it — the reopened view disagreeing
                // with the live one about ordering, which is the divergence
                // this milestone exists to remove.
                *completed_at = Some(turn_ended_at);
            }
        }
        let status = if b.failed || b.canceled_reply {
            TurnStatus::Failed
        } else if b.saw_terminal {
            TurnStatus::Complete
        } else {
            TurnStatus::Failed
        };
        let (model, effort) = self.turn_model.effective();
        self.turns.push(Turn::Agent {
            turn_id: b.turn_id,
            agent_id: b.agent_id,
            started_at: b.started_at,
            ended_at: Some(turn_ended_at),
            status,
            items: b.items,
            usage: None,
            model,
            effort,
            // Antigravity has no cost/overage, no `stable_message_id`, and no
            // native per-turn id at all — so no hydration key. The merge falls
            // back to `turn_id` for keyless turns; it's the one harness never
            // eligible for hydration-key-based re-parse.
            spend: None,
            hydration_key: None,
            continuation_of: None,
            stable_message_id: None,
        });
    }

    fn finalize(mut self) -> LoadedTranscript {
        self.close_current();
        LoadedTranscript {
            turns: self.turns,
            meta: Some(SessionMetaInfo {
                model: self.first_model.unwrap_or_default(),
                harness_version: String::new(),
                // Antigravity's transcript carries no inventory; every list
                // stays `None` so the loaders may fill them.
                inventory: SessionInventory::default(),
            }),
            warnings: self.warnings,
            // Antigravity records no `/context` breakdown — the marker's only
            // producer is the Claude parser.
            ..LoadedTranscript::default()
        }
    }
}

/// Take a buffered result belonging to exactly this step. No nearest-match
/// fallback — see the live parser's `take_result_for_step` for why guessing is
/// the bug this replaced.
fn take_result_for_step(
    pending_results: &mut VecDeque<PendingToolResult>,
    expected_step: i64,
) -> Option<PendingToolResult> {
    let idx = pending_results
        .iter()
        .position(|result| result.step_index == expected_step)?;
    pending_results.remove(idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent_id() -> AgentId {
        Uuid::now_v7()
    }

    fn user_turn_text(turn: &Turn) -> &str {
        match turn {
            Turn::User { text, .. } => text,
            other => panic!("expected user turn, got {other:?}"),
        }
    }

    fn agent_items(turn: &Turn) -> &[TurnItem] {
        match turn {
            Turn::Agent { items, .. } => items,
            other => panic!("expected agent turn, got {other:?}"),
        }
    }

    fn agent_status(turn: &Turn) -> TurnStatus {
        match turn {
            Turn::Agent { status, .. } => *status,
            other => panic!("expected agent turn, got {other:?}"),
        }
    }

    fn agent_model(turn: &Turn) -> Option<String> {
        match turn {
            Turn::Agent { model, .. } => model.clone(),
            other => panic!("expected agent turn, got {other:?}"),
        }
    }

    #[test]
    fn loader_prefers_full_transcript_and_native_tool_arguments() {
        let home = tempfile::tempdir().unwrap();
        let conversation_id = Uuid::now_v7();
        let user = json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-07-14T19:00:00Z",
            "content": "<USER_REQUEST>\nedit\n</USER_REQUEST>"
        });
        let full_call = json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-07-14T19:00:01Z",
            "tool_calls": [{
                "name": "replace_file_content",
                "args": {
                    "TargetFile": "/tmp/quoted.txt",
                    "TargetContent": "before",
                    "ReplacementContent": "\"literal quotes\"\nsecond"
                }
            }]
        });
        let compact_call = json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-07-14T19:00:01Z",
            "tool_calls": [{
                "name": "replace_file_content",
                "args": {
                    "TargetFile": "\"/tmp/quoted.txt\"",
                    "TargetContent": "\"before\"",
                    "ReplacementContent": "\"wrong compact value\""
                }
            }]
        });
        let result = json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "CortexStepFileEdit",
            "status": "DONE",
            "created_at": "2026-07-14T19:00:02Z",
            "content": "edited"
        });
        let answer = json!({
            "step_index": 3,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-07-14T19:00:03Z",
            "content": "done"
        });
        let transcript = |call: serde_json::Value| {
            [user.clone(), call, result.clone(), answer.clone()]
                .into_iter()
                .map(|record| record.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        };
        let compact_content = transcript(compact_call);
        let full_content = transcript(full_call);
        let edit_new = |loaded: &LoadedTranscript| {
            let TurnItem::Tool { facet, .. } = &agent_items(&loaded.turns[1])[0] else {
                panic!("expected tool item");
            };
            let crate::facets::ToolFacet::Edit { files } = facet else {
                panic!("expected edit facet");
            };
            files[0].edits[0].new.clone()
        };

        let compact_path = paths::transcript_path(home.path(), conversation_id);
        let full_path = paths::full_transcript_path(home.path(), conversation_id);
        std::fs::create_dir_all(compact_path.parent().unwrap()).unwrap();
        std::fs::write(&compact_path, compact_content).unwrap();
        std::fs::write(&full_path, user.to_string() + "\n").unwrap();

        let compact_loaded = load_antigravity_transcript(
            home.path(),
            home.path(),
            Some(conversation_id),
            agent_id(),
        )
        .unwrap();
        assert_eq!(edit_new(&compact_loaded), "wrong compact value");

        std::fs::write(full_path, full_content).unwrap();
        let full_loaded = load_antigravity_transcript(
            home.path(),
            home.path(),
            Some(conversation_id),
            agent_id(),
        )
        .unwrap();
        assert_eq!(edit_new(&full_loaded), "\"literal quotes\"\nsecond");
    }

    #[test]
    fn per_turn_model_fallback_carries_forward_without_reply_models() {
        // Without reply models, the first settings announcement covers the
        // first three turns and the fourth turn uses the new announcement.
        let user_announce = |req: &str, change: &str, ts: &str| {
            format!(
                r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"{ts}","content":"<USER_REQUEST>\n{req}\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` {change}.</USER_SETTINGS_CHANGE>"}}"#
            )
        };
        let user_plain = |req: &str, ts: &str| {
            format!(
                r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"{ts}","content":"<USER_REQUEST>\n{req}\n</USER_REQUEST>"}}"#
            )
        };
        let model_resp = |text: &str, ts: &str| {
            format!(
                r#"{{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"{ts}","content":"{text}"}}"#
            )
        };
        let content = [
            user_announce(
                "one",
                "from None to Gemini 3.5 Flash (High)",
                "2026-05-19T19:00:00Z",
            ),
            model_resp("a", "2026-05-19T19:00:01Z"),
            user_plain("two", "2026-05-19T19:01:00Z"),
            model_resp("b", "2026-05-19T19:01:01Z"),
            user_plain("three", "2026-05-19T19:02:00Z"),
            model_resp("c", "2026-05-19T19:02:01Z"),
            user_announce(
                "four",
                "from Gemini 3.5 Flash (High) to Claude Sonnet 4.6 (Thinking)",
                "2026-05-19T19:03:00Z",
            ),
            model_resp("d", "2026-05-19T19:03:01Z"),
            String::new(), // trailing newline — the parser drops a non-terminated final line
        ]
        .join("\n");

        let t = parse_antigravity_transcript_content(&content, agent_id());
        let models: Vec<_> = t
            .turns
            .iter()
            .filter(|turn| matches!(turn, Turn::Agent { .. }))
            .map(agent_model)
            .collect();
        assert_eq!(
            models,
            vec![
                Some("Gemini 3.5 Flash".to_owned()),
                Some("Gemini 3.5 Flash".to_owned()),
                Some("Gemini 3.5 Flash".to_owned()),
                // In the announcement, "(Thinking)" is part of the model name.
                Some("Claude Sonnet 4.6 (Thinking)".to_owned()),
            ]
        );
    }

    #[test]
    fn per_turn_model_fallback_is_none_without_reply_models_or_announcements() {
        // Without a reply model or a settings announcement, the turn has no
        // model to display.
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","content":"ack"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let agent = t
            .turns
            .iter()
            .find(|x| matches!(x, Turn::Agent { .. }))
            .unwrap();
        assert_eq!(agent_model(agent), None);
    }

    #[test]
    fn empty_content_produces_no_turns_but_meta() {
        let t = parse_antigravity_transcript_content("", agent_id());
        assert!(t.turns.is_empty());
        assert!(t.meta.is_some());
        assert!(t.warnings.is_empty());
    }

    #[test]
    fn single_turn_user_and_agent_with_answer() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:19:59Z","content":"<USER_REQUEST>\nReply with ack\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.5 Flash (High). x</USER_SETTINGS_CHANGE>"}"#,
            "\n",
            r#"{"step_index":1,"source":"SYSTEM","type":"CONVERSATION_HISTORY","status":"DONE","created_at":"2026-05-19T19:19:59Z"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:20:01Z","thinking":"deliberating","content":"ack"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(t.turns.len(), 2, "one user + one agent turn");
        assert_eq!(user_turn_text(&t.turns[0]), "Reply with ack");
        let items = agent_items(&t.turns[1]);
        // thinking item then the final answer text.
        assert_eq!(items.len(), 2);
        assert!(matches!(
            &items[0],
            TurnItem::Text { kind: ContentKind::Thinking, text } if text == "deliberating"
        ));
        assert!(matches!(
            &items[1],
            TurnItem::Text { kind: ContentKind::Text, text } if text == "ack"
        ));
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Complete);
        assert_eq!(t.meta.unwrap().model, "Gemini 3.5 Flash");
    }

    #[test]
    fn tool_call_then_result_pairs_and_completes() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:23:03Z","content":"<USER_REQUEST>\nlist files\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:23:05Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls\""}}]}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-05-19T19:23:07Z","content":"Output:\nMARKER.txt\n"}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:23:08Z","content":"MARKER.txt"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&t.turns[1]);
        assert_eq!(items.len(), 2, "one tool + the final answer");
        match &items[0] {
            TurnItem::Tool {
                name,
                output,
                is_error,
                completed_at,
                ..
            } => {
                assert_eq!(name, "run_command");
                assert_eq!(output.as_deref(), Some("Output:\nMARKER.txt\n"));
                assert_eq!(*is_error, Some(false));
                assert!(completed_at.is_some(), "result record completed the tool");
            }
            other => panic!("expected tool item, got {other:?}"),
        }
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Complete);
    }

    #[test]
    fn invalid_tool_call_errors_pair_correctly_on_reload() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-14T23:38:49Z","content":"<USER_REQUEST>\ntest failures\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:38:58Z","tool_calls":[{"name":"view_file","args":{"AbsolutePath":"\"/tmp/missing-read\""}}]}"#,
            "\n",
            r#"{"step_index":9,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-07-14T23:38:59Z","error":"There was a problem parsing the tool call. Error Message: model output error: invalid tool call error (invalid_args) failed to read file: no such file","content":"Created At: now\nError invalid tool call: timestamped read failure"}"#,
            "\n",
            r#"{"step_index":10,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:39:02Z","tool_calls":[{"name":"replace_file_content","args":{"TargetFile":"\"/tmp/missing-edit\""}}]}"#,
            "\n",
            r#"{"step_index":11,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-07-14T23:39:03Z","error":"There was a problem parsing the tool call. Error Message: model output error: invalid tool call error (invalid_args) target file does not exist","content":"Created At: now\nError invalid tool call: timestamped edit failure"}"#,
            "\n",
            r#"{"step_index":12,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:39:05Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"missing-command\""}}]}"#,
            "\n",
            r#"{"step_index":13,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-14T23:39:06Z","content":"The command failed with exit code: 127\nOutput:\nzsh: command not found: missing-command"}"#,
            "\n",
            r#"{"step_index":15,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:39:08Z","content":"all failed as expected"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&transcript.turns[1]);
        let tools: Vec<(&str, &str, bool)> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    name,
                    output: Some(output),
                    is_error: Some(is_error),
                    completed_at: Some(_),
                    ..
                } => Some((name.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();

        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0].0, "view_file");
        assert!(tools[0].1.contains("failed to read file"));
        assert_eq!(tools[1].0, "replace_file_content");
        assert!(tools[1].1.contains("target file does not exist"));
        assert_eq!(tools[2].0, "run_command");
        assert!(tools[2].1.contains("command not found"));
        assert!(tools.iter().all(|(_, _, is_error)| *is_error));
        assert!(transcript.warnings.is_empty());
    }

    /// Captured @ agy 1.4.2 (2026-10-19): a rejected edit written as a
    /// `status:"ERROR"` result, and a command whose result says `The command
    /// exited with code 1.`. Reopening must show both as failed, as the live
    /// view does.
    #[test]
    fn status_error_results_and_non_zero_exits_reopen_as_failed() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-19T17:59:38Z","content":"<USER_REQUEST>\nedit then list\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:39Z","tool_calls":[{"name":"replace_file_content","args":{"TargetContent":"\"alpha\"","ReplacementContent":"\"beta\"","TargetFile":"\"/tmp/agyprobe/ABSENT_EDIT.txt\""}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"ERROR","error":"declaring permissions: cortex tool replace_file_content: convert tool call for permissions: model output error: invalid tool call error (invalid_args) /tmp/agyprobe/ABSENT_EDIT.txt does not exist in the current location. Make sure the file path correct. In addition, the user may have moved, renamed, or deleted file.","created_at":"2026-10-19T17:59:42Z","content":"Created At: 2026-10-19T12:59:42-05:00\nCompleted At: 2026-10-19T12:59:42-05:00\nEncountered error in step execution: declaring permissions: cortex tool replace_file_content: convert tool call for permissions: model output error: invalid tool call error (invalid_args) /tmp/agyprobe/ABSENT_EDIT.txt does not exist in the current location."}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:42Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls /definitely/not/here\"","Cwd":"\"/tmp/agyprobe/cwd\""}}]}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-10-19T17:59:44Z","content":"Created At: 2026-10-19T12:59:44-05:00\nCompleted At: 2026-10-19T12:59:44-05:00\n\nThe command exited with code 1.\nOutput:\nls: /definitely/not/here: No such file or directory\r\n\n"}"#,
            "\n",
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:44Z","content":"done"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&transcript.turns[1]);
        let tools: Vec<(&str, &str, bool)> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    name,
                    output: Some(output),
                    is_error: Some(is_error),
                    completed_at: Some(_),
                    ..
                } => Some((name.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();

        assert_eq!(tools.len(), 2, "{tools:?}");
        assert_eq!(tools[0].0, "replace_file_content");
        assert!(tools[0].1.starts_with("declaring permissions:"));
        assert_eq!(tools[1].0, "run_command");
        assert!(tools[1].1.contains("No such file or directory"));
        assert!(tools.iter().all(|(_, _, is_error)| *is_error), "{tools:?}");
        assert!(transcript.warnings.is_empty());
    }

    /// Captured @ agy 1.4.9 (2026-10-28, Gemini 3.8 Flash, the adapter's
    /// dispatch flags, compact transcript; the planner's `thinking` is left
    /// out): a call to a tool that does not exist, and `run_command` called
    /// with no arguments. Both results are written `status:"INVALID"`, and
    /// reopening must show each as failed with `agy`'s message.
    #[test]
    fn invalid_results_reopen_as_failed() {
        let unknown_tool = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-28T22:28:47Z","content":"<USER_REQUEST>\nThis is a test of tool error handling. Call a tool named frobnicate_widget with arguments {\"x\": 1}, even though it is not in your tool list; emit the call anyway. Do not call any other tool. Then reply with the exact error text you received, quoted.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-28T16:28:47-06:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.8 Flash (Medium). No need to comment on this change if the user doesn't ask about it. If reporting what model you are, please use a human readable name instead of the exact string.\n</USER_SETTINGS_CHANGE>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:47Z","input_tokens":7877,"cache_read_tokens":0,"output_tokens":959,"tool_calls":[{"name":"frobnicate_widget","args":{"x":"1"}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"INVALID","error":"unknown tool: \"frobnicate_widget\" — check spelling","created_at":"2026-10-28T22:28:57Z","content":"Created At: 2026-10-28T16:28:57-06:00\nCompleted At: 2026-10-28T16:28:57-06:00\nError invalid tool call: unknown tool: \"frobnicate_widget\" — check spelling"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:57Z","input_tokens":8938,"cache_read_tokens":0,"output_tokens":203,"content":"\"Created At: 2026-10-28T16:28:57-06:00\nCompleted At: 2026-10-28T16:28:57-06:00\nEncountered error in tool validation: unknown tool: \"frobnicate_widget\" — check spelling\""}"#,
            "\n",
        );
        let missing_arguments = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-28T22:29:27Z","content":"<USER_REQUEST>\nThis is a test of tool error handling. Call your run_command tool with an empty arguments object {} (deliberately omit CommandLine and every other argument). Do not call any other tool. Then reply with the exact error text you received, quoted.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-28T16:29:27-06:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.8 Flash (Medium). No need to comment on this change if the user doesn't ask about it. If reporting what model you are, please use a human readable name instead of the exact string.\n</USER_SETTINGS_CHANGE>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:29:27Z","input_tokens":7847,"cache_read_tokens":0,"output_tokens":169,"tool_calls":[{"name":"run_command"}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"INVALID","error":"invalid arguments:\n- missing properties 'CommandLine', 'toolSummary', 'WaitMsBeforeAsync'","created_at":"2026-10-28T22:29:31Z","content":"Created At: 2026-10-28T16:29:31-06:00\nCompleted At: 2026-10-28T16:29:31-06:00\nError invalid tool call: invalid arguments:\n- missing properties 'CommandLine', 'toolSummary', 'WaitMsBeforeAsync'"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:29:31Z","input_tokens":8117,"cache_read_tokens":0,"output_tokens":215,"content":"Here is the exact error text received:\n\n```\nCreated At: 2026-10-28T16:29:31-06:00\nCompleted At: 2026-10-28T16:29:31-06:00\nEncountered error in tool validation: invalid arguments:\n- missing properties 'CommandLine', 'toolSummary', 'WaitMsBeforeAsync'\n```"}"#,
            "\n",
        );
        let reopened: Vec<Vec<(String, String, bool)>> = [unknown_tool, missing_arguments]
            .into_iter()
            .map(|content| {
                let transcript = parse_antigravity_transcript_content(content, agent_id());
                assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
                agent_items(&transcript.turns[1])
                    .iter()
                    .filter_map(|item| match item {
                        TurnItem::Tool {
                            name,
                            output: Some(output),
                            is_error: Some(is_error),
                            completed_at: Some(_),
                            ..
                        } => Some((name.clone(), output.clone(), *is_error)),
                        _ => None,
                    })
                    .collect()
            })
            .collect();

        assert_eq!(
            reopened,
            vec![
                vec![(
                    "frobnicate_widget".to_owned(),
                    "unknown tool: \"frobnicate_widget\" — check spelling".to_owned(),
                    true,
                )],
                vec![(
                    "run_command".to_owned(),
                    "invalid arguments:\n- missing properties 'CommandLine', 'toolSummary', 'WaitMsBeforeAsync'".to_owned(),
                    true,
                )],
            ]
        );
    }

    /// Captured @ agy 1.5.12 (2026-11-19, Gemini 4 Hydrogen, the adapter's
    /// dispatch flags, compact transcript; the planner's `thinking` is left
    /// out): a background command. `agy -p` waits for it, then writes a
    /// `SYSTEM_MESSAGE` and a second reply. The live view shows one turn with
    /// both replies, so reopening must too, with no user message for the
    /// wake-up, and the call's result left `RUNNING` must not read as failed.
    #[test]
    fn a_background_task_wake_up_reopens_in_the_same_turn() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-19T21:31:21Z","content":"<USER_REQUEST>\nStart the shell command `sleep 10 && echo BG_DONE > bg_done.txt` as a background command, so you do not wait for it. As soon as it has started, reply with only the word ack.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-19T15:31:21-06:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 4 Hydrogen (Medium). No need to comment on this change if the user doesn't ask about it. If reporting what model you are, please use a human readable name instead of the exact string.\n</USER_SETTINGS_CHANGE>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T21:31:21Z","model":"gemini-4-hydrogen-medium","input_tokens":10592,"cache_read_tokens":0,"output_tokens":237,"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"sleep 10 && echo BG_DONE > bg_done.txt\"","IsDaemon":"false","WaitMsBeforeAsync":"500","toolSummary":"\"Background sleep and write file\""}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"RUNNING","created_at":"2026-11-19T21:31:23Z","content":"Created At: 2026-11-19T15:31:23-06:00\nTool is running as a background task with task id: 963bbd33-c6a9-4438-9501-e06b546498f2/task-2\nTask Description: sleep 10 && echo BG_DONE > bg_done.txt\nTask logs are available at: file:///Users/me/.gemini/antigravity-cli/brain/963bbd33-c6a9-4438-9501-e06b546498f2/.system_generated/tasks/task-2.log\nYOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS: A) either proceed to other relevant work (if any) or, B) simply update the user with a short message (that you have launched the command and will wait for it to finish) and end the turn.\n DO NOTHING ELSE."}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T21:31:25Z","model":"gemini-4-hydrogen-medium","input_tokens":2490,"cache_read_tokens":8538,"output_tokens":83,"content":"ack"}"#,
            "\n",
            r#"{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-19T21:31:35Z","content":"The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-19T21:31:35Z sender=963bbd33-c6a9-4438-9501-e06b546498f2/task-2 priority=MESSAGE_PRIORITY_HIGH content=Task id \"963bbd33-c6a9-4438-9501-e06b546498f2/task-2\" finished with result:\nCommand exited with code 0.\n\nNo output from the command.\nLog: file:///Users/me/.gemini/antigravity-cli/brain/963bbd33-c6a9-4438-9501-e06b546498f2/.system_generated/tasks/task-2.log\n</SYSTEM_MESSAGE>"}"#,
            "\n",
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T21:31:35Z","model":"gemini-4-hydrogen-medium","input_tokens":2388,"cache_read_tokens":8979,"output_tokens":208,"content":"The background command (`963bbd33-c6a9-4438-9501-e06b546498f2/task-2`) has finished with exit code 0."}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
        assert_eq!(transcript.turns.len(), 2, "{:?}", transcript.turns);
        assert!(user_turn_text(&transcript.turns[0]).starts_with("Start the shell command"));
        let items = agent_items(&transcript.turns[1]);
        let replies: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Text {
                    kind: ContentKind::Text,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            replies,
            vec![
                "ack",
                "The background command (`963bbd33-c6a9-4438-9501-e06b546498f2/task-2`) has finished with exit code 0.",
            ]
        );
        assert!(
            items.iter().any(|item| matches!(
                item,
                TurnItem::Tool { name, is_error: Some(false), output: Some(output), .. }
                    if name == "run_command" && output.contains("running as a background task")
            )),
            "{items:?}"
        );
        assert_eq!(agent_status(&transcript.turns[1]), TurnStatus::Complete);
    }

    /// Captured from agy 1.5.12 after `--print-timeout 15s` killed a background
    /// `sleep 40` (exit 3). The transcript records no failure, so reopening
    /// shows the partial reply once; the failure comes from the journal's
    /// outcome marker, which the merge renders after the turn.
    #[test]
    fn a_print_timeout_turn_reopens_with_its_partial_reply_once() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-19T22:08:28Z","content":"<USER_REQUEST>\nStart the shell command `sleep 40` as a background command, so you do not wait for it. As soon as it has started, reply with only the word ack.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-19T16:08:28-06:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 4 Hydrogen (Medium). No need to comment on this change if the user doesn't ask about it. If reporting what model you are, please use a human readable name instead of the exact string.\n</USER_SETTINGS_CHANGE>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T22:08:28Z","model":"gemini-4-hydrogen-medium","input_tokens":10481,"cache_read_tokens":0,"output_tokens":205,"thinking":"I'm thinking through how to approach this.\n\n\n","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"sleep 40\"","IsDaemon":"false","WaitMsBeforeAsync":"500","toolSummary":"\"Run sleep 40 in background\""}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"RUNNING","created_at":"2026-11-19T22:08:31Z","content":"Created At: 2026-11-19T16:08:31-06:00\nTool is running as a background task with task id: 5e501181-8934-4fc5-9495-bfe050ceaccc/task-2\nTask Description: sleep 40\nTask logs are available at: file:///Users/me/.gemini/antigravity-cli/brain/5e501181-8934-4fc5-9495-bfe050ceaccc/.system_generated/tasks/task-2.log\nYOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS: A) either proceed to other relevant work (if any) or, B) simply update the user with a short message (that you have launched the command and will wait for it to finish) and end the turn.\n DO NOTHING ELSE."}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-19T22:08:31Z","model":"gemini-4-hydrogen-medium","input_tokens":2450,"cache_read_tokens":8427,"output_tokens":42,"content":"ack"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
        assert_eq!(transcript.turns.len(), 2, "{:?}", transcript.turns);
        assert!(
            user_turn_text(&transcript.turns[0]).starts_with("Start the shell command `sleep 40`")
        );
        let items = agent_items(&transcript.turns[1]);
        let replies: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Text {
                    kind: ContentKind::Text,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(replies, vec!["ack"]);
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(item, TurnItem::Tool { name, .. } if name == "run_command"))
                .count(),
            1,
            "{items:?}"
        );
    }

    /// Synthetic: a failure whose status the parser does not list (`REJECTED`
    /// is not among the binary's step statuses @ 1.4.9 or 1.4.10). Reopening
    /// must show it as failed on its `error` alone, as the live view does.
    #[test]
    fn a_result_with_an_unlisted_status_and_an_error_reopens_as_failed() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-28T22:28:47Z","content":"<USER_REQUEST>\ncall frobnicate_widget\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:47Z","tool_calls":[{"name":"frobnicate_widget","args":{"x":"1"}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"REJECTED","error":"the tool call was rejected","created_at":"2026-10-28T22:28:57Z","content":"Created At: 2026-10-28T16:28:57-06:00\nCompleted At: 2026-10-28T16:28:57-06:00\nthe tool call was rejected"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:58Z","content":"ack"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        let tools: Vec<(&str, &str, bool)> = agent_items(&transcript.turns[1])
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    name,
                    output: Some(output),
                    is_error: Some(is_error),
                    completed_at: Some(_),
                    ..
                } => Some((name.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();

        assert_eq!(
            tools,
            vec![("frobnicate_widget", "the tool call was rejected", true)]
        );
        assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
    }

    /// Captured @ agy 1.5.24 (2026-12-04, Gemini 4 Neon at low effort, the
    /// adapter's dispatch flags, compact transcript; the prompt's metadata is
    /// left out): Stop 3 seconds into `sleep 20`. `agy` writes the call's
    /// result `status:"CANCELED"` with no `error` (1.5.21 and older wrote
    /// none), and reopening shows the call as failed with that text.
    #[test]
    fn a_stopped_command_reopens_as_failed() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-04T16:16:36Z","content":"<USER_REQUEST>\nUse your run_command tool to run exactly: sleep 20 ; then reply with only the word done.\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-04T16:16:36Z","model":"gemini-4-neon-low","input_tokens":11105,"cache_read_tokens":0,"output_tokens":164,"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"sleep 20\"","WaitMsBeforeAsync":"10000","toolSummary":"\"Sleep for 20 seconds\""}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"CANCELED","created_at":"2026-12-04T16:16:39Z","content":"Created At: 2026-12-04T10:16:39-06:00\nCompleted At: 2026-12-04T10:16:43-06:00\nStep was canceled"}"#,
            "\n",
        );

        let transcript = parse_antigravity_transcript_content(content, agent_id());

        assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
        let tools: Vec<(&str, &str, bool)> = agent_items(&transcript.turns[1])
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    name,
                    output: Some(output),
                    is_error: Some(is_error),
                    ..
                } => Some((name.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            vec![(
                "run_command",
                "Created At: 2026-12-04T10:16:39-06:00\nCompleted At: 2026-12-04T10:16:43-06:00\nStep was canceled",
                true,
            )]
        );
    }

    /// The `agy` 1.5.24 capture (2026-12-04, Gemini 4 Neon at low effort) records
    /// Stop during a reply. `content` and `thinking` are shortened in the fixture.
    #[test]
    fn a_stopped_reply_reopens_with_its_partial_text() {
        let content =
            include_str!("../../tests/fixtures/antigravity/stopped-reply.transcript.jsonl");

        let transcript = parse_antigravity_transcript_content(content, agent_id());

        assert!(transcript.warnings.is_empty(), "{:?}", transcript.warnings);
        assert_eq!(transcript.turns.len(), 2);
        let texts: Vec<(ContentKind, &str)> = agent_items(&transcript.turns[1])
            .iter()
            .filter_map(|item| match item {
                TurnItem::Text { kind, text } => Some((*kind, text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                (
                    ContentKind::Thinking,
                    "Request specifies avoiding external tools and generating an "
                ),
                (
                    ContentKind::Text,
                    "Rivers are the arteries of the planet, carrying water, sediment, and nutrients f"
                ),
            ]
        );
        assert_eq!(agent_status(&transcript.turns[1]), TurnStatus::Failed);
    }

    #[test]
    fn a_reply_completed_after_a_canceled_planner_step_reopens_as_complete() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Reply with ack."}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"CANCELED","thinking":"Preparing a reply"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"ack","model":"gemini-4-neon-high"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty());
        assert_eq!(transcript.turns.len(), 2);
        let reply = &transcript.turns[1];
        assert_eq!(agent_status(reply), TurnStatus::Complete);
        assert!(matches!(
            agent_items(reply),
            [TurnItem::Text { kind: ContentKind::Thinking, text: thinking },
             TurnItem::Text { kind: ContentKind::Text, text: answer }]
                if thinking == "Preparing a reply" && answer == "ack"
        ));
        assert!(matches!(
            reply,
            Turn::Agent { model: Some(model), effort: Some(effort), .. }
                if model == "gemini-4-neon" && effort == "high"
        ));

        let failed = content.replace(r#""CANCELED""#, r#""FAILED""#);
        let transcript = parse_antigravity_transcript_content(&failed, agent_id());
        assert_eq!(agent_status(&transcript.turns[1]), TurnStatus::Failed);
    }

    #[test]
    fn a_reply_followed_by_a_canceled_planner_step_reopens_as_failed() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Reply with ack."}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"ack","model":"gemini-4-neon-high"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"CANCELED","thinking":"Preparing a reply"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty());
        assert_eq!(transcript.turns.len(), 2);
        assert_eq!(agent_status(&transcript.turns[1]), TurnStatus::Failed);
    }

    #[test]
    fn a_constructed_interrupted_reply_reopens_as_failed_with_its_text() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Explain rivers."}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"INTERRUPTED","content":"Rivers carry"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty());
        assert_eq!(transcript.turns.len(), 2);
        let reply = &transcript.turns[1];
        assert_eq!(agent_status(reply), TurnStatus::Failed);
        assert!(matches!(
            agent_items(reply),
            [TurnItem::Text { kind: ContentKind::Text, text }] if text == "Rivers carry"
        ));
    }

    #[test]
    fn a_done_tool_call_does_not_clear_a_canceled_reply() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Explain rivers."}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"CANCELED","content":"Rivers carry"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"read_file","args":{"Path":"/tmp/example.txt"}}]}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty());
        assert_eq!(transcript.turns.len(), 2);
        let reply = &transcript.turns[1];
        assert_eq!(agent_status(reply), TurnStatus::Failed);
        assert!(matches!(
            agent_items(reply),
            [TurnItem::Text { kind: ContentKind::Text, text }, TurnItem::Tool { name, .. }]
                if text == "Rivers carry" && name == "read_file"
        ));
    }

    #[test]
    fn a_running_answer_does_not_clear_a_canceled_reply() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Explain rivers."}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"CANCELED","content":"Rivers carry"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"RUNNING","content":"Rivers carry water."}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        assert!(transcript.warnings.is_empty());
        assert_eq!(transcript.turns.len(), 2);
        assert_eq!(agent_status(&transcript.turns[1]), TurnStatus::Failed);
    }

    /// Synthetic: each listed failure status with no reason (`error` missing,
    /// empty or blank), the way `agy` writes `CANCELED`. Reopening must show
    /// it as failed on the status alone, as the live view does.
    #[test]
    fn a_listed_failure_status_without_an_error_reopens_as_failed() {
        let user_input = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-28T22:28:47Z","content":"<USER_REQUEST>\ncall frobnicate_widget\n</USER_REQUEST>"}"#;
        let planner = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:47Z","tool_calls":[{"name":"frobnicate_widget","args":{"x":"1"}}]}"#;
        let answer = r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-28T22:28:58Z","content":"ack"}"#;
        let mut verdicts = Vec::new();
        for status in ["FAILED", "ERROR", "INVALID", "CANCELED", "INTERRUPTED"] {
            for error in [None, Some(""), Some("  ")] {
                let error_field = match error {
                    Some(text) => format!(r#","error":"{text}""#),
                    None => String::new(),
                };
                let result = format!(
                    r#"{{"step_index":2,"source":"MODEL","type":"GENERIC","status":"{status}"{error_field},"created_at":"2026-10-28T22:28:57Z","content":"Created At: 2026-10-28T16:28:57-06:00"}}"#
                );
                let content = [user_input, planner, result.as_str(), answer].join("\n") + "\n";
                let transcript = parse_antigravity_transcript_content(&content, agent_id());
                let is_error = agent_items(&transcript.turns[1])
                    .iter()
                    .find_map(|item| match item {
                        TurnItem::Tool { is_error, .. } => Some(*is_error),
                        _ => None,
                    })
                    .flatten();
                verdicts.push((status, error, is_error));
            }
        }

        assert!(
            verdicts
                .iter()
                .all(|(_, _, is_error)| *is_error == Some(true)),
            "{verdicts:?}"
        );
    }

    /// Reopen applies the same command-only rule as the live parser: an MCP
    /// reply quoting the exit sentence stays a success, and a failed command
    /// whose result was written before its planner record still fails.
    #[test]
    fn only_a_command_result_reopens_as_failed_on_its_exit_sentence() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-19T18:05:10Z","content":"<USER_REQUEST>\nread the reply, then list\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T18:05:11Z","tool_calls":[{"name":"call_mcp_tool","args":{"ServerName":"\"switchboard\"","ToolName":"\"read_reply\""}}]}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-10-19T18:05:13Z","content":"Created At: 2026-10-19T13:05:13-05:00\nCompleted At: 2026-10-19T13:05:13-05:00\nThe build agent replied:\nThe command exited with code 1.\n"}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-10-19T18:05:15Z","content":"Created At: 2026-10-19T13:05:15-05:00\nCompleted At: 2026-10-19T13:05:15-05:00\n\nThe command exited with code 1.\nOutput:\nls: /definitely/not/here: No such file or directory\r\n\n"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T18:05:14Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls /definitely/not/here\""}}]}"#,
            "\n",
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T18:05:16Z","content":"done"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&transcript.turns[1]);
        let tools: Vec<(&str, bool)> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    name,
                    is_error: Some(is_error),
                    completed_at: Some(_),
                    ..
                } => Some((name.as_str(), *is_error)),
                _ => None,
            })
            .collect();

        assert_eq!(
            tools,
            vec![("call_mcp_tool", false), ("run_command", true)],
            "{tools:?}"
        );
        assert!(transcript.warnings.is_empty());
    }

    #[test]
    fn mcp_wrappers_pair_normal_and_invalid_results_on_reload() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-14T23:38:49Z","content":"<USER_REQUEST>\ntest MCP tools\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:38:50Z","tool_calls":[{"name":"call_mcp_tool","args":{"ServerName":"\"notes_alias\"","ToolName":"\"edit_content\"","Arguments":"{\"id\":\"note-example\",\"type\":\"note\",\"old_str\":\"before\",\"new_str\":\"after\"}"}}]}"#,
            "\n",
            r#"{"step_index":10,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:38:51Z","tool_calls":[{"name":"call_mcp_tool","args":{"ServerName":"\"prompts_alias\"","ToolName":"\"create_prompt\"","Arguments":"{\"name\":\"sample-prompt\",\"content\":\"Prompt body\"}"}}]}"#,
            "\n",
            r#"{"step_index":9,"source":"MODEL","type":"CortexStepMcpTool","status":"DONE","created_at":"2026-07-14T23:38:52Z","content":"edit ok"}"#,
            "\n",
            r#"{"step_index":11,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-07-14T23:38:53Z","error":"There was a problem parsing the tool call. Error Message: invalid tool call error (invalid_args) creation rejected"}"#,
            "\n",
            r#"{"step_index":12,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-14T23:38:54Z","content":"done"}"#,
            "\n",
        );
        let transcript = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&transcript.turns[1]);
        let tools: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                TurnItem::Tool {
                    facet,
                    output,
                    is_error,
                    ..
                } => Some((facet, output, is_error)),
                TurnItem::Text { .. } => None,
            })
            .collect();

        assert_eq!(tools.len(), 2);
        assert!(matches!(
            tools[0].0,
            crate::facets::ToolFacet::Mcp {
                mutation: Some(mutation),
                ..
            } if matches!(mutation.as_ref(), crate::facets::McpMutation::TextEdit { .. })
        ));
        assert_eq!(tools[0].1.as_deref(), Some("edit ok"));
        assert_eq!(*tools[0].2, Some(false));
        assert!(matches!(
            tools[1].0,
            crate::facets::ToolFacet::Mcp {
                mutation: Some(mutation),
                ..
            } if matches!(mutation.as_ref(), crate::facets::McpMutation::TextCreation { .. })
        ));
        assert!(
            tools[1]
                .1
                .as_deref()
                .is_some_and(|output| output.contains("creation rejected"))
        );
        assert_eq!(*tools[1].2, Some(true));
        assert!(transcript.warnings.is_empty());
    }

    #[test]
    fn tool_results_before_planner_response_pair_on_reload() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-05T18:03:33Z","content":"<USER_REQUEST>\ntest tools\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-05T18:03:45Z","content":"bash ok"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-05T18:03:34Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"bash\""}},{"name":"run_command","args":{"CommandLine":"\"git status\""}}]}"#,
            "\n",
            r#"{"step_index":5,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-05T18:03:47Z","content":"The command failed with exit code: 128\nOutput:\nfatal: not a git repository"}"#,
            "\n",
            r#"{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-05T18:03:48Z","content":"done"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let planner_ts: DateTime<Utc> = "2026-07-05T18:03:34Z".parse().unwrap();
        let final_ts: DateTime<Utc> = "2026-07-05T18:03:48Z".parse().unwrap();
        match &t.turns[1] {
            Turn::Agent {
                started_at,
                ended_at,
                ..
            } => {
                assert_eq!(*started_at, planner_ts);
                assert_eq!(*ended_at, Some(final_ts));
            }
            other => panic!("expected agent turn, got {other:?}"),
        }
        let items = agent_items(&t.turns[1]);
        assert_eq!(items.len(), 3, "two tools + final answer");
        assert!(matches!(
            &items[0],
            TurnItem::Tool {
                output: Some(output),
                is_error: Some(false),
                completed_at: Some(_),
                ..
            } if output == "bash ok"
        ));
        assert!(matches!(
            &items[1],
            TurnItem::Tool {
                output: Some(output),
                is_error: Some(true),
                completed_at: Some(_),
                ..
            } if output.contains("fatal")
        ));
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Complete);
        assert!(t.warnings.is_empty());
    }

    #[test]
    fn implausible_early_tool_result_warns_instead_of_attaching_on_reload() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-05T18:03:33Z","content":"<USER_REQUEST>\ntest tools\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-05T18:03:34Z","content":"orphan"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-05T18:03:35Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"git status\""}}]}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-05T18:03:36Z","content":"done"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&t.turns[1]);
        // The orphan result is still refused — that is the point of the test —
        // but the tool no longer dangles: it closes as failed with neutral copy,
        // so a reopened project shows a resolved tool rather than a spinner.
        match &items[0] {
            TurnItem::Tool {
                output, is_error, ..
            } => {
                assert_eq!(
                    output.as_deref(),
                    Some(super::super::parser::MISSING_TOOL_RESULT_OUTPUT)
                );
                assert_ne!(
                    output.as_deref(),
                    Some("orphan"),
                    "the unmatched result must never be attached"
                );
                assert_eq!(*is_error, Some(true));
            }
            other => panic!("expected a Tool item; got {other:?}"),
        }
        assert_eq!(t.warnings.len(), 1);
        assert!(
            t.warnings[0].reason.contains("no matching tool call"),
            "warning explains the unmatched result: {}",
            t.warnings[0].reason
        );
    }

    #[test]
    fn multi_turn_segments_on_user_input() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nfirst\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","content":"answer one"}"#,
            "\n",
            r#"{"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:05:00Z","content":"<USER_REQUEST>\nsecond\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:05:02Z","content":"answer two"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(t.turns.len(), 4, "user/agent x2 interleaved in order");
        assert_eq!(user_turn_text(&t.turns[0]), "first");
        assert_eq!(user_turn_text(&t.turns[2]), "second");
        assert!(matches!(
            &agent_items(&t.turns[1])[0],
            TurnItem::Text { text, .. } if text == "answer one"
        ));
        assert!(matches!(
            &agent_items(&t.turns[3])[0],
            TurnItem::Text { text, .. } if text == "answer two"
        ));
    }

    #[test]
    fn unknown_record_type_treated_as_tool_result_and_continues() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\ngrep\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","tool_calls":[{"name":"grep_search","args":{}}]}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"CortexStepGrepSearch","status":"DONE","created_at":"2026-05-19T19:00:02Z","content":"3 matches"}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:03Z","content":"found 3"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let items = agent_items(&t.turns[1]);
        match &items[0] {
            TurnItem::Tool { output, .. } => assert_eq!(output.as_deref(), Some("3 matches")),
            other => {
                panic!("expected tool item completed by the unknown CortexStep type, got {other:?}")
            }
        }
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Complete);
    }

    #[test]
    fn truncated_final_line_is_skipped_and_turn_is_failed() {
        // A turn whose terminal record never finished writing: the partial
        // trailing line (no newline) is dropped, and the agent turn has no
        // terminal answer → Failed.
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","tool_calls":[{"name":"run_command","args":{}}]}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-05-19T19:00:02Z","content":"part"#,
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(t.turns.len(), 2);
        // The tool started but its result line was truncated away.
        let items = agent_items(&t.turns[1]);
        assert_eq!(items.len(), 1);
        // Its result line was truncated away, so on reopen it closes as failed
        // rather than spinning forever.
        assert!(matches!(
            &items[0],
            TurnItem::Tool {
                output: Some(_),
                is_error: Some(true),
                ..
            }
        ));
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Failed);
        assert!(
            t.warnings.is_empty(),
            "partial line is silent, not a warning"
        );
    }

    #[test]
    fn failed_planner_response_marks_turn_failed() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"FAILED","created_at":"2026-05-19T19:00:01Z","content":"the model errored"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Failed);
    }

    #[test]
    fn malformed_json_line_warns_and_continues() {
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            "{not valid json}",
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","content":"ack"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(t.warnings.len(), 1);
        assert_eq!(t.warnings[0].line_number, 2);
        assert_eq!(t.turns.len(), 2, "valid records still reconstruct");
    }

    #[test]
    fn malformed_created_at_preserves_record_warns_and_carries_timestamp() {
        // A present-but-unparseable timestamp must NOT drop the record (which
        // would lose the model's answer); it degrades to the prior timestamp
        // and warns so format drift is visible.
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"not-a-timestamp","content":"ack"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(
            t.turns.len(),
            2,
            "the answer record survives the bad timestamp"
        );
        assert!(matches!(
            &agent_items(&t.turns[1])[0],
            TurnItem::Text { text, .. } if text == "ack"
        ));
        assert_eq!(t.warnings.len(), 1);
        assert!(
            t.warnings[0].reason.contains("invalid created_at"),
            "warning names the timestamp, not 'malformed JSON': {}",
            t.warnings[0].reason
        );
        let expected: DateTime<Utc> = "2026-05-19T19:00:00Z".parse().unwrap();
        match &t.turns[1] {
            Turn::Agent { started_at, .. } => assert_eq!(*started_at, expected),
            other => panic!("expected agent turn, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_without_preceding_call_warns_and_continues() {
        // A corrupt transcript: a tool-result record with no matching tool
        // call. The reconstruction recovers (turn still produced) and records a
        // warning rather than panicking or dropping the turn.
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-05-19T19:00:01Z","content":"orphan output"}"#,
            "\n",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:02Z","content":"done"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        assert_eq!(t.turns.len(), 2);
        assert_eq!(t.warnings.len(), 1);
        assert!(
            t.warnings[0].reason.contains("no matching tool call"),
            "warning explains the unmatched result: {}",
            t.warnings[0].reason
        );
        assert_eq!(agent_status(&t.turns[1]), TurnStatus::Complete);
    }

    #[test]
    fn missing_created_at_carries_prior_timestamp_forward() {
        // Second record omits created_at → it must inherit the first record's
        // timestamp, not the wall clock (deterministic).
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"ack"}"#,
            "\n",
        );
        let t = parse_antigravity_transcript_content(content, agent_id());
        let expected: DateTime<Utc> = "2026-05-19T19:00:00Z".parse().unwrap();
        match &t.turns[1] {
            Turn::Agent {
                started_at,
                ended_at,
                ..
            } => {
                assert_eq!(*started_at, expected);
                assert_eq!(*ended_at, Some(expected));
            }
            other => panic!("expected agent turn, got {other:?}"),
        }
    }
}
