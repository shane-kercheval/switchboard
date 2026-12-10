//! Switchboard prompts — the provider framework, the local file-based prompt
//! provider, and the MCP-server provider. Pure Rust, no Tauri.
//!
//! A **prompt** is a reusable, optionally parameterized text template resolved
//! from a **provider**. Providers are addressed by prefix (`local:<name>`,
//! `<provider>:<name>`); the `local` prefix is reserved for the built-in file
//! store. The prompt/argument data model mirrors the MCP `prompts/list` shape so
//! the local and MCP providers share one type. See `docs/system-design.md` §6
//! and the milestone plan for the design.
//!
//! Config-directory resolution and the secret-store backend live in `desktop/src-tauri`
//! (it owns the `directories`/`SWITCHBOARD_CONFIG_DIR` logic and the keychain);
//! this crate takes already-resolved paths and an injected [`SecretStore`] so
//! dev-instance isolation and test hermeticity stay intact.

mod builtin;
mod config;
mod local;
mod mcp;
mod model;
mod oauth;
mod preflight;
mod provider;
mod secret;
mod service;
mod signin;

pub use builtin::builtin_prompt_content;
pub use config::{McpAuth, McpProviderConfig, McpTransport, PromptConfig, resolve_local_dirs};
pub use model::{BUILTIN_PROVIDER, LOCAL_PROVIDER, Prompt, PromptArgument, PromptId};
pub use secret::{InMemorySecretStore, SecretStore, SecretStoreError};
pub use service::{
    McpProviderInfo, PromptResolutionSnapshot, PromptService, PromptSource, ProviderStatus,
    RenderedPrompt, SyncOutcome,
};
pub use signin::BrowserOpener;

pub use error::PromptError;

mod error {
    use std::path::PathBuf;

    /// Errors raised while listing or rendering prompts. Carries enough context
    /// to be actionable; never embeds secrets (the local provider has none, and
    /// the future MCP provider must redact bearer tokens at its own boundary).
    #[derive(Debug, thiserror::Error)]
    #[non_exhaustive]
    pub enum PromptError {
        /// The address string was not a well-formed `provider:name` pair.
        #[error(
            "malformed prompt id {input:?}: expected `provider:name` with both parts non-empty"
        )]
        MalformedId { input: String },

        /// No provider is registered under the requested prefix.
        #[error("unknown prompt provider {provider:?}")]
        ProviderNotFound { provider: String },

        /// The provider has no prompt with the requested name.
        #[error("prompt {name:?} not found in provider {provider:?}")]
        PromptNotFound { provider: String, name: String },

        /// A required argument was not supplied.
        #[error("missing required argument {argument:?} for prompt {name:?}")]
        MissingRequiredArgument { name: String, argument: String },

        /// An argument was supplied that the prompt does not declare. Local
        /// rejects unknown args to match the MCP server's strict behavior, so a
        /// prompt behaves identically whichever store it lives in.
        #[error("unknown argument {argument:?} for prompt {name:?}; valid arguments: {valid}")]
        UnknownArgument {
            name: String,
            argument: String,
            valid: String,
        },

        /// The prompt file's frontmatter could not be parsed.
        #[error("invalid prompt frontmatter in {path}: {message}")]
        Frontmatter { path: PathBuf, message: String },

        /// The template body failed to render.
        #[error("failed to render prompt {name:?}: {message}")]
        Render { name: String, message: String },

        /// A filesystem error while reading a prompt file.
        #[error("I/O error reading prompt at {path}: {source}")]
        Io {
            path: PathBuf,
            #[source]
            source: std::io::Error,
        },

        /// Could not connect to (or initialize a session with) an MCP provider.
        /// `message` is the transport/SDK error — never a bearer token.
        #[error("could not reach MCP provider {provider:?}: {message}")]
        McpConnect { provider: String, message: String },

        /// A provider's prompt list kept returning a next page past `max_pages`,
        /// `rmcp`'s limit for following one list.
        #[error(
            "MCP provider {provider:?} returned more than {max_pages} pages of prompts, the most Switchboard reads"
        )]
        McpTooManyPages { provider: String, max_pages: usize },

        /// An MCP `prompts/get` failed for a reason other than bad arguments.
        #[error("MCP provider {provider:?} failed to render prompt {name:?}: {message}")]
        McpRequest {
            provider: String,
            name: String,
            message: String,
        },

        /// The MCP server rejected the supplied arguments (`-32602` invalid
        /// params — bad name or missing/invalid required argument). The server's
        /// message is surfaced (it typically names the offending argument).
        #[error("MCP provider {provider:?} rejected arguments for prompt {name:?}: {message}")]
        McpInvalidArguments {
            provider: String,
            name: String,
            message: String,
        },

        /// `prompts/get` succeeded but returned no text content (only image /
        /// resource parts, which v1 drops) — there is nothing to send.
        #[error("MCP prompt {name:?} from provider {provider:?} produced no text content")]
        McpEmptyContent { provider: String, name: String },

        /// A provider name supplied to add/update is not a usable addressing
        /// prefix (empty, a reserved prefix `local`/`builtin`, or contains `:`).
        #[error(
            "invalid provider name {name:?}: must be non-empty, not a reserved prefix (`local`, `builtin`), and contain no `:`"
        )]
        InvalidProviderName { name: String },

        /// A provider with this name is already configured.
        #[error("an MCP provider named {name:?} already exists")]
        DuplicateProvider { name: String },

        /// Writing the user-global `config.yaml` failed (I/O, or it isn't a YAML
        /// mapping we can safely round-trip).
        #[error("could not update {path}: {message}")]
        ConfigWrite { path: PathBuf, message: String },

        /// The service has no resolved config path (the disabled service); there
        /// is nowhere to persist provider config.
        #[error("prompt providers are not configured (no config path)")]
        NotConfigured,

        /// The secret store could not store or delete a credential.
        #[error(transparent)]
        Secret(#[from] crate::secret::SecretStoreError),

        /// An OAuth provider failed a mandatory validation gate (the preflight)
        /// before any credential was sent: bad URL, resource-identity mismatch,
        /// non-HTTPS endpoint, or missing PKCE support. `message` names the
        /// specific gate and, for identity mismatches, both compared values.
        #[error("OAuth validation failed for provider {provider:?}: {message}")]
        OAuthValidation { provider: String, message: String },

        /// An OAuth provider has no usable credentials: the typed
        /// `AuthorizationRequired` probe found none before any request, or the
        /// server answered 401 and rmcp's refresh and retry could not recover
        /// (see [`crate::ProviderStatus`]). The app's render command maps this variant
        /// (alone — every other error crosses IPC as a flat string) into a
        /// typed needs-sign-in outcome, which is what lets the composer launch
        /// the provider's browser sign-in at the point of use; the service
        /// also records it as the provider's `needs_auth` status so Settings
        /// agrees with what the composer reported.
        #[error("MCP provider {provider:?} needs sign-in before its prompts can be used")]
        McpNeedsAuth { provider: String },

        /// A browser sign-in or sign-out flow failed: consent was denied, the
        /// callback never arrived, registration or the token exchange failed,
        /// or the provider isn't configured for OAuth. `message` is readable
        /// and never contains an authorization code or token.
        #[error("OAuth flow failed for MCP provider {provider:?}: {message}")]
        OAuthFlow { provider: String, message: String },
    }
}
