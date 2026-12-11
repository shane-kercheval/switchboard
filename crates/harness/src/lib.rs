//! Switchboard harness adapters.
//!
//! Defines the `HarnessAdapter` trait and provides four implementations:
//! - `ClaudeCodeAdapter` — spawns `claude -p` and maps stream-json output to events.
//! - `CodexAdapter` — spawns `codex exec --json` and maps the Codex stream-event
//!   vocabulary to events. Separate module from Claude because Codex's vocabulary
//!   differs structurally (no envelope wrapper; `item.started` / `item.completed`;
//!   `thread.started` for session capture).
//! - `MockHarnessAdapter` — emits canned events in-process; no subprocess needed.
//!   Select via `SWITCHBOARD_HARNESS=mock` at app startup.

pub mod adapter;
pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod context_report;
pub mod events;
pub mod facets;
pub mod forward;
pub mod meta_sidecar;
pub mod mock;
pub mod model_list;
pub mod own_mcp;
mod parser;
pub mod resume;
pub mod subprocess;
pub mod transcript;
pub mod turnmeta_sidecar;

pub use adapter::{
    DispatchError, DispatchOptions, EventStream, HarnessAdapter, MAX_PROMPT_BYTES,
    check_prompt_size,
};
pub use antigravity::AntigravityAdapter;
pub use antigravity::session_file::load_antigravity_transcript;
pub use claude_code::{
    ClaudeCodeAdapter, claude_session_file_path, claude_transport_prompt, load_claude_transcript,
};
pub use codex::account_usage::{
    ACCOUNT_USAGE_TIMEOUT, AccountUsageError, CodexAccountUsage, read_account_usage,
};
pub use codex::fork::{CODEX_FORK_TIMEOUT, CodexForkError, fork_codex_session};
pub use codex::session_file::{
    AttachLookupError, find_codex_session_file_for_attach, load_codex_transcript,
};
pub use codex::{CodexAdapter, CodexConfigSources, CodexLocator, CodexRunFlags, codex_version};
pub use context_report::{ContextCategory, ContextItem, ContextReport};
pub use events::{
    AdapterEvent, AnnouncedSendKind, CancelSource, ContentKind, ContextWindowSource, FailureKind,
    McpServerStatus, MessageFailureKind, MessageId, NormalizedEvent, PluginEntry, RateLimitSource,
    SessionInventory, SessionMetaSource, SettingPair, SkillEntry, ToolKind, TurnId, TurnOutcome,
    TurnSpend, TurnUsage,
};
pub use facets::{
    EditChange, EditPair, EditedFile, Finding, FindingOutcome, FindingVerdict, FindingsReport,
    McpMutation, McpMutationField, TodoItem, ToolFacet,
};
pub use forward::{
    ForwardedBlock, TextCapture, compose_forwarded_message, empty_sources_reason,
    is_forwardable_text, latest_completed_agent_text, turn_answer_text,
};
pub use mock::{MockHarnessAdapter, MockScenario};
pub use own_mcp::{OWN_MCP_SERVER_NAME, OwnMcpServer};
pub use resume::interactive_resume_command;
pub use transcript::{
    CompactedContext, InheritedHistoryGap, LoadTranscriptError, LoadedTranscript, ParseWarning,
    SessionMetaInfo, SystemMarker, Turn, TurnItem, TurnStatus, UserPromptSource,
};
