//! Tauri host crate. Owns the command surface, the `AppHandleEmitter`
//! bridging the dispatcher to Tauri's event system, and adapter selection
//! at startup. Business logic lives in `commands` and `state`; this file
//! is the Tauri wiring layer.

mod admission;
#[cfg(test)]
mod antigravity_models;
mod commands;
mod dispatch_context;
mod emitter;
mod error;
mod git_registry;
mod harness_usage;
mod journal;
mod lifecycle;
mod locator_sink;
pub mod mcp;
mod metadata;
mod notification;
pub mod ops;
mod preferences;
mod secret_store;
mod session_lock;
mod state;
#[cfg(target_os = "macos")]
mod update;
mod wake_lock;
#[cfg(target_os = "macos")]
mod window_geometry;
pub mod workflow;
mod workflow_commands;
mod workspace;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use switchboard_dispatcher::EventEmitter;
use switchboard_harness::{
    AntigravityAdapter, ClaudeCodeAdapter, CodexAdapter, HarnessAdapter, MockHarnessAdapter,
};
use tauri::{Emitter, Manager, State};
use tokio::io::AsyncWriteExt;

use crate::wake_lock::WakeLockEmitter;

use crate::commands::ProjectConversation;

#[cfg(target_os = "macos")]
const CLOSE_WINDOW_MENU_IDS: [&str; 2] = ["close-window-file", "close-window-window"];
#[cfg(target_os = "macos")]
const QUIT_MENU_ID: &str = "quit-switchboard";

/// Build the standard macOS menu with Close and Quit routed through the app's
/// lifecycle policy. The custom Close item keeps the native Cmd+W accelerator
/// while hiding rather than destroying the main window; the custom Quit item
/// avoids `AppKit`'s direct `terminate:` path so active-work confirmation runs.
#[cfg(target_os = "macos")]
fn macos_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{
        AboutMetadata, HELP_SUBMENU_ID, Menu, MenuItem, PredefinedMenuItem, Submenu,
        WINDOW_SUBMENU_ID,
    };

    let package = app.package_info();
    let config = app.config();
    let about = AboutMetadata {
        name: Some(package.name.clone()),
        version: Some(package.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config
            .bundle
            .publisher
            .clone()
            .map(|publisher| vec![publisher]),
        ..Default::default()
    };
    let file_close = MenuItem::with_id(
        app,
        CLOSE_WINDOW_MENU_IDS[0],
        "Close Window",
        true,
        Some("CmdOrCtrl+W"),
    )?;
    let window_close = MenuItem::with_id(
        app,
        CLOSE_WINDOW_MENU_IDS[1],
        "Close Window",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        QUIT_MENU_ID,
        format!("Quit {}", package.name),
        true,
        Some("CmdOrCtrl+Q"),
    )?;
    let window_menu = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &window_close,
        ],
    )?;
    let help_menu = Submenu::with_id_and_items(app, HELP_SUBMENU_ID, "Help", true, &[])?;

    Menu::with_items(
        app,
        &[
            &Submenu::with_items(
                app,
                package.name.clone(),
                true,
                &[
                    &PredefinedMenuItem::about(app, None, Some(about))?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::services(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::hide(app, None)?,
                    &PredefinedMenuItem::hide_others(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &quit,
                ],
            )?,
            &Submenu::with_items(app, "File", true, &[&file_close])?,
            &Submenu::with_items(
                app,
                "Edit",
                true,
                &[
                    &PredefinedMenuItem::undo(app, None)?,
                    &PredefinedMenuItem::redo(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::cut(app, None)?,
                    &PredefinedMenuItem::copy(app, None)?,
                    &PredefinedMenuItem::paste(app, None)?,
                    &PredefinedMenuItem::select_all(app, None)?,
                ],
            )?,
            &Submenu::with_items(
                app,
                "View",
                true,
                &[&PredefinedMenuItem::fullscreen(app, None)?],
            )?,
            &window_menu,
            &help_menu,
        ],
    )
}

#[cfg(target_os = "macos")]
async fn app_has_active_work(app: &tauri::AppHandle) -> bool {
    match app.try_state::<AppState>() {
        Some(state) => crate::commands::app_has_active_work(&state).await,
        None => false,
    }
}

/// What the app does once an orderly shutdown has stopped all work.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterShutdown {
    Exit,
    /// Start the app again, after an update replaced its bundle.
    Restart,
}

/// Stop all work, approve the exit, and then exit or restart. Quit and an
/// update share everything up to the approval, which comes before the
/// restart because the `ExitRequested` handler would otherwise start a quit
/// confirmation for an exit it cannot prevent.
#[cfg(target_os = "macos")]
pub(crate) async fn finish_orderly_shutdown(app: tauri::AppHandle, after: AfterShutdown) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    save_main_window_geometry(&app);
    let access = app.try_state::<crate::mcp::AgentAccess>();
    crate::commands::shut_down_all_work(&state, async {
        if let Some(access) = access.as_deref() {
            access.shut_down().await;
        }
    })
    .await;
    if let Some(coordinator) = app.try_state::<crate::lifecycle::QuitCoordinator>() {
        coordinator.approve_exit();
        // Capture a move or resize made while shutdown work was draining.
        save_main_window_geometry(&app);
        crate::update::restart_marker::end_process(
            after,
            update_restart_marker_path().as_deref(),
            || app.exit(0),
            || app.request_restart(),
        );
    }
}

#[cfg(target_os = "macos")]
#[tauri::command]
async fn get_update_state(
    updates: State<'_, crate::update::Updates>,
) -> Result<crate::update::UpdateSnapshot, String> {
    Ok(updates.snapshot())
}

/// Start a check and return without waiting for it; the state's events report
/// its progress.
#[cfg(target_os = "macos")]
#[tauri::command]
async fn check_for_update(updates: State<'_, crate::update::Updates>) -> Result<(), String> {
    let updates = updates.inner().clone();
    tauri::async_runtime::spawn(async move { updates.check().await });
    Ok(())
}

/// Install the downloaded update, then shut down as Quit does and restart.
#[cfg(target_os = "macos")]
#[tauri::command]
async fn install_update(
    app: tauri::AppHandle,
    updates: State<'_, crate::update::Updates>,
    coordinator: State<'_, crate::lifecycle::QuitCoordinator>,
    state: State<'_, AppState>,
) -> Result<(), crate::update::InstallError> {
    let state = state.inner();
    crate::update::install_update_impl(&updates, &coordinator, &state.intake, || {
        crate::commands::app_has_active_work(state)
    })
    .await?;
    finish_orderly_shutdown(app, AfterShutdown::Restart).await;
    Ok(())
}

#[cfg(target_os = "macos")]
fn save_main_window_geometry(app: &tauri::AppHandle) {
    if let (Some(window), Some(path)) = (app.get_webview_window("main"), window_geometry_path())
        && let Err(error) = window_geometry::save_window_bounds(&window, &path)
    {
        tracing::warn!(path = %path.display(), %error, "could not save window bounds");
    }
}

#[cfg(target_os = "macos")]
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Refuse to start, and say why where the user can read it.
///
/// A `setup` error becomes a panic in the builder's `expect`, which for an app
/// launched from Finder is a process that exits before a window exists, with
/// the reason in a crash log nobody opens. The store's refusals are written to
/// be read — a blocked migration names the project and the file to repair — so
/// they are shown in a blocking native dialog first. Exiting afterwards is
/// abrupt but correct at this point: nothing has been created that a clean
/// shutdown would need to unwind.
fn abort_startup(app: &tauri::AppHandle, message: &str) -> ! {
    use tauri_plugin_dialog::{DialogExt as _, MessageDialogKind};

    // `scripts/check-launch.sh` fails a release build whose output holds this
    // title, because the dialog below keeps the process running.
    const TITLE: &str = "Switchboard can't start";
    eprintln!("{TITLE}: {message}");
    app.dialog()
        .message(message)
        .title(TITLE)
        .kind(MessageDialogKind::Error)
        .blocking_show();
    std::process::exit(1)
}

#[cfg(target_os = "macos")]
fn start_quit_confirmation(app: tauri::AppHandle) {
    use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};

    tauri::async_runtime::spawn(async move {
        if !app_has_active_work(&app).await {
            let should_shutdown = app
                .try_state::<crate::lifecycle::QuitCoordinator>()
                .is_some_and(|coordinator| coordinator.begin_shutdown());
            if should_shutdown {
                finish_orderly_shutdown(app, AfterShutdown::Exit).await;
            }
            return;
        }

        let should_confirm = app
            .try_state::<crate::lifecycle::QuitCoordinator>()
            .is_some_and(|coordinator| coordinator.begin_confirmation());
        if !should_confirm {
            return;
        }

        let app_for_dialog = app.clone();
        let mut dialog = app
            .dialog()
            .message("Agents, queued messages, or workflows are still active. Quitting will cancel that work before Switchboard closes.")
            .title("Quit Switchboard?")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Quit Anyway".to_owned(),
                "Cancel".to_owned(),
            ));
        if let Some(window) = app.get_webview_window("main") {
            dialog = dialog.parent(&window);
        }
        dialog.show(move |quit| {
            if quit {
                let should_shutdown = app_for_dialog
                    .try_state::<crate::lifecycle::QuitCoordinator>()
                    .is_some_and(|coordinator| coordinator.begin_shutdown());
                if should_shutdown {
                    tauri::async_runtime::spawn(finish_orderly_shutdown(
                        app_for_dialog.clone(),
                        AfterShutdown::Exit,
                    ));
                }
            } else if let Some(coordinator) =
                app_for_dialog.try_state::<crate::lifecycle::QuitCoordinator>()
            {
                coordinator.cancel();
            }
        });
    });
}

#[cfg(target_os = "macos")]
fn handle_macos_run_event(app: &tauri::AppHandle, event: tauri::RunEvent) {
    match event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } if label == "main" => {
            api.prevent_close();
            if let Some(window) = app.get_webview_window("main") {
                save_main_window_geometry(app);
                let _ = window.hide();
            }
        }
        tauri::RunEvent::Reopen { .. } => {
            show_main_window(app);
        }
        tauri::RunEvent::ExitRequested { api, .. } => {
            let Some(coordinator) = app.try_state::<crate::lifecycle::QuitCoordinator>() else {
                return;
            };
            if coordinator.exit_is_approved() {
                return;
            }
            api.prevent_exit();
            if coordinator.begin() {
                start_quit_confirmation(app.clone());
            }
        }
        _ => {}
    }
}
use crate::commands::{
    AUTOCREATE_PATH_WAIT, AgentSessionFingerprint, AgentSessionInfo, DirectoryInfo, ForwardArg,
    ForwardOutcome, HarnessInstallStatus, RepoListing, SessionFileForEditor, StagedAttachment,
    WorkspaceStatus, add_mcp_provider_impl, add_tracked_repo_impl, agent_session_info_impl,
    attach_agent_impl, branch_comparison_file_diff_impl, branch_comparison_impl, cancel_agent_impl,
    cancel_forward_impl, cancel_send_impl, cancel_turn_impl, change_agent_selection_impl,
    changed_files_impl, check_antigravity_auth_impl, check_antigravity_binary_impl,
    check_claude_auth_impl, check_claude_binary_impl, check_codex_auth_impl,
    check_codex_binary_impl, commit_changed_files_impl, commit_file_diff_impl, commit_ranges_impl,
    compact_agent_impl, context_report_agent_impl, copy_builtin_prompt_impl, create_agent_impl,
    create_project_impl, delete_project_impl, editor_open_argv, existing_attachment_paths_impl,
    fetch_repo_impl, file_diff_impl, fork_agent_impl, forward_message_impl, forward_prompt_impl,
    get_harness_usage_impl, get_preferences_impl, get_prompt_source_impl, harness_adapter_for,
    install_status_for_adapter, list_agents_impl, list_mcp_providers_impl, list_message_pins_impl,
    list_projects_impl, list_prompts_impl, list_tracked_repos_from_inputs,
    load_project_conversation_impl, migrate_message_pin_impl,
    open_branch_comparison_file_difftool_impl, open_commit_file_difftool_impl, open_project_impl,
    open_worktree_file_difftool_impl, parse_uuid, pick_directory_impl,
    project_session_fingerprints_impl, read_codex_account_usage_impl,
    read_tracked_repo_from_inputs, recheck_harness_installs_impl, reclaim_project_attachments_impl,
    remove_agent_impl, remove_mcp_provider_impl, remove_message_pins_impl,
    remove_queued_message_impl, remove_tracked_repo_impl, rename_agent_impl, rename_project_impl,
    render_prompt_impl, reorder_agents_impl, resolve_saved_prompt_fresh_impl,
    resolve_saved_prompt_impl, resume_agent_in_terminal_impl, reveal_in_finder_argv,
    search_project_files_in_root, search_project_files_root_impl, session_file_for_editor,
    set_active_project_impl, set_harness_usage_impl, set_message_pin_impl, set_preferences_impl,
    set_project_archived_impl, set_project_directory_impl, set_visible_project_impl,
    sign_in_mcp_provider_impl, sign_out_mcp_provider_impl,
    spawn_prompt_resolution_change_notifications, stage_attachment_impl, stage_pasted_text_impl,
    sync_prompts_and_notify, terminal_open_argv, test_mcp_connection_impl,
    test_saved_mcp_provider_impl, tracked_repos_inputs, tracked_roots, validate_external_url,
    workspace_status_impl,
};
use crate::error::AppError;
use crate::harness_usage::HarnessUsage;
use crate::preferences::Preferences;
use crate::state::AppState;
use crate::workflow_commands::{
    WorkflowFormDescriptor, WorkflowListing, WorkflowRunInfo, abandon_workflow_run_impl,
    cancel_workflow_run_impl, copy_builtin_workflow_impl, describe_workflow_form_cache_only_impl,
    describe_workflow_form_fresh_impl, list_workflow_runs_impl, list_workflows_impl,
    user_workflows_dir, validate_workflow_invocation_impl,
};

use switchboard_core::{
    AgentRecord, Attachment, HarnessKind, MessagePin, ProjectId, ProjectSummary,
};
use switchboard_git::{
    BranchComparison, BranchKind, ChangeKind, ChangedFile, CommitChanges, FileDiff, GitCommitRange,
};
use switchboard_harness::subprocess::PathSource;
use switchboard_prompts::{McpProviderInfo, Prompt, PromptSource};
use switchboard_workflow::InputValue;
use uuid::Uuid;

/// Emitted once the login-shell PATH capture settles. The frontend re-probes
/// install status on receipt — detection is only as good as the PATH behind it,
/// and that PATH arrives asynchronously.
const HARNESS_PATH_RESOLVED_EVENT: &str = "harness_path_resolved";

/// Structured activation-command failure. The diagnostic remains separate
/// from the discriminant so the frontend never infers recovery actions from
/// user-facing prose. Unknown future variants must degrade to `other` on an
/// older frontend, where destructive recovery stays unavailable.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
enum ActivationCommandError {
    ProjectNotLoaded { message: String },
    ProjectLocked { message: String },
    Other { message: String },
}

impl From<AppError> for ActivationCommandError {
    fn from(error: AppError) -> Self {
        let message = error.to_string();
        match error {
            AppError::ProjectNotLoaded(_) => Self::ProjectNotLoaded { message },
            AppError::ProjectLocked(_) => Self::ProjectLocked { message },
            _ => Self::Other { message },
        }
    }
}

/// Bridge the harness crate's PATH-revision stream to the frontend event.
///
/// Subscribing here rather than registering a callback in the harness crate
/// keeps the Tauri concern in the Tauri layer, and means the resolver has a
/// single publication point instead of notifying three audiences from two
/// places. Only *terminal* transitions are emitted: an invalidation or a capture
/// starting also advances the revision, and telling the frontend to re-probe
/// then would just cost it a round-trip to learn nothing has settled yet.
#[cfg(target_os = "macos")]
fn spawn_path_resolved_emitter(app: tauri::AppHandle) {
    use switchboard_harness::subprocess::PathSource;

    let mut revisions = switchboard_harness::subprocess::subscribe_revisions();
    tauri::async_runtime::spawn(async move {
        loop {
            // Checked before waiting, not only after: if the PATH settled before
            // this task got scheduled, `changed()` would never fire for that
            // publish and the frontend would sit on its provisional answer until
            // the backstop. Emitting is idempotent — the frontend re-probe is
            // generation-guarded — so a redundant emit costs one round-trip and
            // a missed one costs 30 seconds of spinner.
            if switchboard_harness::subprocess::path_source() != PathSource::Capturing {
                let _ = app.emit(HARNESS_PATH_RESOLVED_EVENT, ());
            }
            if revisions.changed().await.is_err() {
                break;
            }
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn spawn_path_resolved_emitter(_app: tauri::AppHandle) {}

#[tauri::command]
async fn check_claude_binary(state: State<'_, AppState>) -> Result<(), String> {
    check_claude_binary_impl(state.inner()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_codex_binary(state: State<'_, AppState>) -> Result<(), String> {
    check_codex_binary_impl(state.inner()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_codex_auth() -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    check_codex_auth_impl(&home).map_err(|e| e.to_string())
}

/// The Codex account's metered quotas. `None` is "no reading available".
///
/// **`Ok` always.** A background meter refresh has no failure the frontend
/// could act on, so every failure mode collapses to `None` and the `Err` arm is
/// unreachable by construction. It exists only because Tauri requires an async
/// command taking a reference — here `State` — to return a `Result`; the
/// meaningful signature is `Option`. See [`read_codex_account_usage_impl`],
/// which also owns the mock-mode gate and the log de-duplication.
///
/// The binary name matches `CodexAdapter::new()`'s: production resolves `codex`
/// on the login-shell PATH, and there is no configured override to honour. How
/// long that resolution waits for the capture is decided by
/// [`read_codex_account_usage_impl`], not here.
#[tauri::command]
async fn read_codex_account_usage(
    state: State<'_, AppState>,
) -> Result<Option<switchboard_harness::CodexAccountUsage>, String> {
    Ok(read_codex_account_usage_impl(
        state.inner(),
        std::path::Path::new("codex"),
        switchboard_harness::ACCOUNT_USAGE_TIMEOUT,
    )
    .await)
}

#[tauri::command]
async fn read_antigravity_account_usage(
    state: State<'_, AppState>,
) -> Result<Option<switchboard_harness::antigravity::account_usage::AntigravityAccountUsage>, String>
{
    Ok(commands::read_antigravity_account_usage_impl(
        state.inner(),
        std::path::Path::new("agy"),
        switchboard_harness::antigravity::account_usage::ACCOUNT_USAGE_TIMEOUT,
    )
    .await)
}

#[tauri::command]
async fn check_antigravity_binary(state: State<'_, AppState>) -> Result<(), String> {
    check_antigravity_binary_impl(state.inner()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_antigravity_auth() -> Result<(), String> {
    // No `$HOME` forwarding: Antigravity's auth lives in the macOS
    // Keychain, not under `$HOME`. See the impl docstring.
    check_antigravity_auth_impl().map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_claude_auth() -> Result<(), String> {
    // No `$HOME` forwarding: Claude's auth lives in the macOS Keychain.
    check_claude_auth_impl().map_err(|e| e.to_string())
}

/// Probing shells out (`which`, then `<binary> --version`), so it runs on the
/// blocking pool rather than occupying an async worker — the frontend fires one
/// of these per harness concurrently.
#[tauri::command]
async fn get_harness_install_status(
    state: State<'_, AppState>,
    harness: HarnessKind,
) -> Result<HarnessInstallStatus, String> {
    let adapter = harness_adapter_for(state.inner(), harness);
    tauri::async_runtime::spawn_blocking(move || install_status_for_adapter(adapter.as_deref()))
        .await
        .map_err(|e| e.to_string())
}

/// Wait (bounded) for the login-shell PATH to resolve, then report where it came
/// from. Used by auto-create, which gets one shot: it runs once per project
/// creation and cannot retroactively add agents it skipped. Returns
/// [`PathSource::Capturing`] if the wait expires, which the caller surfaces
/// rather than swallowing.
#[tauri::command]
async fn await_harness_path() -> Result<PathSource, String> {
    Ok(switchboard_harness::subprocess::ensure_path_settled(AUTOCREATE_PATH_WAIT).await)
}

/// Re-read the login-shell PATH and report where the result came from, so the
/// UI can say "couldn't read your shell's PATH" instead of silently showing the
/// same list again. Blocking (it waits for the shell), hence `spawn_blocking`.
#[tauri::command]
async fn recheck_harness_installs() -> Result<PathSource, String> {
    tauri::async_runtime::spawn_blocking(recheck_harness_installs_impl)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_directory(state: State<'_, AppState>, path: String) -> Result<DirectoryInfo, String> {
    pick_directory_impl(state.inner(), &path).map_err(|e| e.to_string())
}

/// Repair a project whose working directory moved or was recreated elsewhere.
/// This project only; a sibling recording the same old folder is repaired on
/// its own.
#[tauri::command]
async fn set_project_directory(
    state: State<'_, AppState>,
    project_id: String,
    new_path: String,
) -> Result<(), String> {
    let pid = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    set_project_directory_impl(state.inner(), pid, &new_path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_projects(
    state: State<'_, AppState>,
) -> Result<Vec<commands::DesktopProjectListing>, String> {
    list_projects_impl(state.inner())
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn archived_project_activity(
    state: State<'_, AppState>,
    project_id: ProjectId,
) -> Result<ops::read::ArchivedProjectActivity, String> {
    Ok(ops::read::archived_project_activity(state.inner(), project_id).await)
}

#[tauri::command]
async fn list_message_pins(
    state: State<'_, AppState>,
    project_id: ProjectId,
) -> Result<Vec<MessagePin>, String> {
    list_message_pins_impl(state.inner(), project_id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_message_pin(
    state: State<'_, AppState>,
    project_id: ProjectId,
    key: String,
    pinned: bool,
) -> Result<Vec<MessagePin>, String> {
    set_message_pin_impl(state.inner(), project_id, &key, pinned).map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_message_pins(
    state: State<'_, AppState>,
    project_id: ProjectId,
    keys: Vec<String>,
) -> Result<Vec<MessagePin>, String> {
    remove_message_pins_impl(state.inner(), project_id, &keys).map_err(|e| e.to_string())
}

#[tauri::command]
async fn migrate_message_pin(
    state: State<'_, AppState>,
    project_id: ProjectId,
    from_key: String,
    to_key: String,
) -> Result<Vec<MessagePin>, String> {
    migrate_message_pin_impl(state.inner(), project_id, &from_key, &to_key)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn workspace_status(state: State<'_, AppState>) -> Result<WorkspaceStatus, String> {
    Ok(workspace_status_impl(state.inner()))
}

/// List all prompts across configured providers (user-global; no project
/// argument). Reads local providers this milestone; never hits the network.
#[tauri::command]
async fn list_prompts(state: State<'_, AppState>) -> Result<Vec<Prompt>, String> {
    Ok(list_prompts_impl(state.inner()))
}

/// Resolve one persisted prompt selection against the latest coherent provider
/// snapshot without touching credentials or the network.
#[tauri::command]
async fn resolve_saved_prompt(
    state: State<'_, AppState>,
    provider: String,
    name: String,
) -> Result<commands::SavedPromptResolution, String> {
    Ok(resolve_saved_prompt_impl(state.inner(), &provider, &name))
}

/// Explicit recovery for a saved prompt: performs at most one conditional MCP
/// refresh before returning a terminal provider-aware verdict.
#[tauri::command]
async fn resolve_saved_prompt_fresh(
    state: State<'_, AppState>,
    provider: String,
    name: String,
) -> Result<commands::SavedPromptResolution, String> {
    Ok(resolve_saved_prompt_fresh_impl(state.inner(), &provider, &name).await)
}

/// Render `name` from `provider` with `args`, returning a typed outcome: the
/// finished text, or a needs-sign-in determination the composer acts on by
/// launching the provider's browser sign-in. Serves both preview and send —
/// the caller passes the identical args map. May touch the network (MCP
/// `prompts/get`), hence async.
#[tauri::command]
async fn render_prompt(
    state: State<'_, AppState>,
    provider: String,
    name: String,
    args: std::collections::BTreeMap<String, String>,
) -> Result<commands::RenderPromptOutcome, String> {
    render_prompt_impl(state.inner(), &provider, &name, &args)
        .await
        .map_err(|e| e.to_string())
}

/// The raw, unrendered template body of a `builtin` or `local` prompt, for a
/// read-only preview. `null` for an MCP provider (no un-rendered source over the
/// protocol) or a prompt that doesn't resolve — the caller falls back to metadata.
#[tauri::command]
async fn get_prompt_source(
    state: State<'_, AppState>,
    provider: String,
    name: String,
) -> Result<Option<PromptSource>, String> {
    Ok(get_prompt_source_impl(state.inner(), &provider, &name))
}

/// Rebuild the cached prompt list from all configured providers. Wired to the
/// Settings "Sync" button; used to pick up prompts edited on a server mid-session.
#[tauri::command]
async fn sync_prompts(state: State<'_, AppState>) -> Result<(), String> {
    let state = state.inner();
    sync_prompts_and_notify(state.prompts.clone(), Arc::clone(&state.emitter)).await;
    Ok(())
}

/// Configured MCP providers with status, for the Settings list.
#[tauri::command]
async fn list_mcp_providers(state: State<'_, AppState>) -> Result<Vec<McpProviderInfo>, String> {
    Ok(list_mcp_providers_impl(state.inner()).await)
}

/// Add a generic MCP server (name + URL + auth mode). `auth` is optional on
/// the wire and defaults to bearer, so existing callers are unaffected; the
/// bearer token applies only to bearer mode (OAuth providers are added
/// credential-less and then signed in).
#[tauri::command]
async fn add_mcp_provider(
    state: State<'_, AppState>,
    name: String,
    url: String,
    auth: Option<switchboard_prompts::McpAuth>,
    bearer: Option<String>,
) -> Result<(), String> {
    add_mcp_provider_impl(
        state.inner(),
        &name,
        &url,
        auth.unwrap_or_default(),
        bearer.as_deref(),
    )
    .map_err(|e| e.to_string())
}

/// Remove a configured MCP server (deletes its config entry and stored token).
#[tauri::command]
async fn remove_mcp_provider(state: State<'_, AppState>, name: String) -> Result<(), String> {
    remove_mcp_provider_impl(state.inner(), &name).map_err(|e| e.to_string())
}

/// Run the browser sign-in flow for a saved OAuth provider. Long-running: it
/// resolves only when the user completes (or abandons) the browser flow.
#[tauri::command]
async fn sign_in_mcp_provider(state: State<'_, AppState>, name: String) -> Result<(), String> {
    sign_in_mcp_provider_impl(state.inner(), &name)
        .await
        .map_err(|e| e.to_string())
}

/// Sign out an OAuth provider: clears its tokens, keeps its registration.
#[tauri::command]
async fn sign_out_mcp_provider(state: State<'_, AppState>, name: String) -> Result<(), String> {
    sign_out_mcp_provider_impl(state.inner(), &name)
        .await
        .map_err(|e| e.to_string())
}

/// Probe a saved MCP server by name with its stored credentials — the
/// row-level Test action. Returns a provider status, never an error (except
/// for an unknown name).
#[tauri::command]
async fn test_saved_mcp_provider(
    state: State<'_, AppState>,
    name: String,
) -> Result<switchboard_prompts::ProviderStatus, String> {
    test_saved_mcp_provider_impl(state.inner(), &name)
        .await
        .map_err(|e| e.to_string())
}

/// Probe a candidate MCP server (connect + list) before saving; returns the
/// number of prompts it exposes.
#[tauri::command]
async fn test_mcp_connection(
    state: State<'_, AppState>,
    url: String,
    bearer: Option<String>,
) -> Result<usize, String> {
    test_mcp_connection_impl(state.inner(), &url, bearer)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_tracked_repo(state: State<'_, AppState>, path: String) -> Result<(), String> {
    add_tracked_repo_impl(state.inner(), &path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_tracked_repo(state: State<'_, AppState>, path: String) -> Result<(), String> {
    // Infallible by design — `Result` matches the idempotent-ack convention of
    // the `cancel_*` commands. Registry persistence is best-effort and logged in
    // `persist_git_registry`, deliberately not surfaced here.
    remove_tracked_repo_impl(state.inner(), &path);
    Ok(())
}

#[tauri::command]
async fn list_tracked_repos(state: State<'_, AppState>) -> Result<Vec<RepoListing>, String> {
    // Snapshot the cheap state-derived inputs on the async thread, then run the
    // synchronous `git2` reads on a blocking worker (decision 8) so they don't
    // stall the async runtime.
    let inputs = tracked_repos_inputs(state.inner());
    tauri::async_runtime::spawn_blocking(move || list_tracked_repos_from_inputs(&inputs))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn read_tracked_repo(
    state: State<'_, AppState>,
    path: String,
) -> Result<RepoListing, String> {
    let inputs = tracked_repos_inputs(state.inner());
    tauri::async_runtime::spawn_blocking(move || read_tracked_repo_from_inputs(&path, &inputs))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn fetch_repo(state: State<'_, AppState>, path: String) -> Result<(), String> {
    fetch_repo_impl(state.inner(), &path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn changed_files(
    state: State<'_, AppState>,
    path: String,
) -> Result<Vec<ChangedFile>, String> {
    // Snapshot tracked roots on the async thread, then run the synchronous `git2`
    // read on a blocking worker — consistent with the other Git-view reads, and
    // gated on the tracked set so an untracked path returns empty, not live data.
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || changed_files_impl(&roots, &path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn file_diff(
    state: State<'_, AppState>,
    path: String,
    file: String,
) -> Result<FileDiff, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || file_diff_impl(&roots, &path, &file))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn branch_commits(
    state: State<'_, AppState>,
    repo_root: String,
    kind: BranchKind,
    name: String,
) -> Result<Vec<GitCommitRange>, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        commit_ranges_impl(&roots, &repo_root, kind, &name)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn commit_changed_files(
    state: State<'_, AppState>,
    repo_root: String,
    oid: String,
) -> Result<CommitChanges, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        commit_changed_files_impl(&roots, &repo_root, &oid)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn commit_file_diff(
    state: State<'_, AppState>,
    repo_root: String,
    oid: String,
    file: String,
) -> Result<FileDiff, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        commit_file_diff_impl(&roots, &repo_root, &oid, &file)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn branch_comparison(
    state: State<'_, AppState>,
    repo_root: String,
    kind: BranchKind,
    name: String,
    base_kind: Option<BranchKind>,
    base_name: Option<String>,
    worktree_path: Option<String>,
) -> Result<Option<BranchComparison>, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        branch_comparison_impl(
            &roots,
            &repo_root,
            kind,
            &name,
            base_kind,
            base_name.as_deref(),
            worktree_path.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn branch_comparison_file_diff(
    state: State<'_, AppState>,
    repo_root: String,
    merge_base_oid: String,
    head_oid: String,
    worktree_path: Option<String>,
    file: String,
) -> Result<FileDiff, String> {
    let roots = tracked_roots(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        branch_comparison_file_diff_impl(
            &roots,
            &repo_root,
            &merge_base_oid,
            &head_oid,
            worktree_path.as_deref(),
            &file,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// Whether macOS will actually show a notification right now. Exists because the
/// failure modes are silent and mutually indistinguishable from inside the app:
/// a denied permission, every presentation channel switched off in System
/// Settings, and an unsigned or unbundled build all produce exactly the same
/// nothing. Without this, "I never see notifications" has no diagnosis.
#[tauri::command]
async fn notification_availability() -> crate::notification::NotificationAvailability {
    crate::notification::availability().await
}

/// Ask for notification permission if the user's preference wants notifications.
/// Idempotent per process; a disabled preference leaves the once-flag unclaimed
/// so enabling it later still prompts.
fn request_notification_authorization(state: &AppState) {
    crate::notification::warm_authorization(
        &state.notification_gate,
        get_preferences_impl(state).notify_on_completion,
    );
}

/// Post a notification the frontend composed. The *text* is a frontend concern
/// (it is UI copy); the *policy* — window focus, the viewed project, the user's
/// preferences — stays in the notifier, so this cannot be used to bypass it.
#[tauri::command]
async fn notify(
    state: State<'_, AppState>,
    project_id: ProjectId,
    title: String,
    body: String,
) -> Result<(), String> {
    state.notifier.notify(project_id, &title, &body);
    Ok(())
}

#[tauri::command]
async fn set_visible_project(
    state: State<'_, AppState>,
    project_id: Option<ProjectId>,
    seq: u64,
) -> Result<(), String> {
    set_visible_project_impl(state.inner(), project_id, seq);
    Ok(())
}

#[tauri::command]
async fn get_preferences(state: State<'_, AppState>) -> Result<Preferences, String> {
    Ok(get_preferences_impl(state.inner()))
}

/// The persisted quota snapshots, read once at startup to seed the frontend
/// store. Live readings reach the frontend on the normal event stream, so this is
/// only the across-restart half.
#[tauri::command]
async fn get_harness_usage(state: State<'_, AppState>) -> Result<HarnessUsage, String> {
    Ok(get_harness_usage_impl(state.inner()))
}

/// Replace the persisted snapshots with the frontend's map. Whole-map, because
/// the frontend owns the rule for which reading wins and a per-key merge here
/// would be a second copy of it.
#[tauri::command]
async fn set_harness_usage(state: State<'_, AppState>, usage: HarnessUsage) -> Result<(), String> {
    set_harness_usage_impl(state.inner(), usage);
    Ok(())
}

#[tauri::command]
async fn set_preferences(
    state: State<'_, AppState>,
    preferences: Preferences,
) -> Result<(), String> {
    // Only the *transition* warms authorization: prompting on any save while the
    // preference happens to be on would fire it for an unrelated Git or built-ins
    // change, which is a needless surprise.
    let was_enabled = get_preferences_impl(state.inner()).notify_on_completion;
    let now_enabled = preferences.notify_on_completion;
    let result = set_preferences_impl(state.inner(), &preferences).map_err(|e| e.to_string());
    // Warmed even when persistence failed: `set_preferences_impl` updates the
    // in-memory value before writing, so this session *does* have notifications
    // on and should be able to show them. The write error still reaches the UI.
    if !was_enabled && now_enabled {
        // Switching notifications on is itself a request for them, and Settings
        // is good context for the prompt. Without this, a user who enables the
        // setting *during* a long-running turn would never be asked — no further
        // dispatch would occur — and the completion would silently never arrive.
        request_notification_authorization(state.inner());
    }
    result
}

#[tauri::command]
async fn create_project(
    state: State<'_, AppState>,
    name: String,
    directory: String,
) -> Result<ProjectSummary, String> {
    create_project_impl(state.inner(), &name, &directory).map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_project(
    state: State<'_, AppState>,
    project_id: String,
    new_name: String,
) -> Result<commands::DesktopProjectListing, String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    rename_project_impl(state.inner(), id, &new_name)
        .map(Into::into)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_project(state: State<'_, AppState>, project_id: String) -> Result<(), String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    delete_project_impl(state.inner(), id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_project_archived(
    state: State<'_, AppState>,
    project_id: String,
    archived: bool,
) -> Result<(), String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    set_project_archived_impl(state.inner(), id, archived)
        .await
        .map(|_changed| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_project(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<ProjectSummary, ActivationCommandError> {
    let id = parse_uuid(&project_id).map_err(ActivationCommandError::from)?;
    open_project_impl(state.inner(), id).map_err(ActivationCommandError::from)
}

#[tauri::command]
async fn set_active_project(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<(), ActivationCommandError> {
    let id = parse_uuid(&project_id).map_err(ActivationCommandError::from)?;
    set_active_project_impl(state.inner(), id).map_err(ActivationCommandError::from)
}

#[tauri::command]
async fn create_agent(
    state: State<'_, AppState>,
    name: String,
    harness: HarnessKind,
    selection: switchboard_core::AgentSelection,
) -> Result<AgentRecord, String> {
    create_agent_impl(state.inner(), &name, harness, selection).map_err(|e| e.to_string())
}

/// Branch an agent's conversation into a new one. Registration only — the
/// caller sends the branch's first message immediately after, which is what
/// actually materializes it (see `fork_agent_impl`).
#[tauri::command]
async fn fork_agent(state: State<'_, AppState>, agent_id: String) -> Result<AgentRecord, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let state = state.inner();
    fork_agent_impl(state, id, &home, &state.codex_binary)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn fork_and_send(
    state: State<'_, AppState>,
    project_id: ProjectId,
    archive_revision: u64,
    source_agent_id: switchboard_core::AgentId,
    send_id: switchboard_core::SendId,
    prompt: String,
    attachments: Vec<Attachment>,
) -> Result<commands::DesktopForkResult, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let result = commands::fork_and_send_impl(
        state.inner(),
        commands::DesktopForkSend {
            project_id,
            archive_revision,
            source_agent_id,
            send_id,
            prompt,
            attachments,
        },
        &home,
    )
    .await
    .map_err(|error| error.to_string())?;
    if result.outcome.is_ok() {
        request_notification_authorization(state.inner());
    }
    Ok(result)
}

/// Change the parts of an agent's selection the user changed. Every absent
/// part is left as it is, so another client's change to a different setting
/// survives (see `SelectionChanges`).
#[tauri::command]
async fn set_agent_selection(
    state: State<'_, AppState>,
    agent_id: String,
    changes: crate::ops::change::SelectionChanges,
) -> Result<AgentRecord, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    change_agent_selection_impl(state.inner(), id, &changes).map_err(|e| e.to_string())
}

/// Agent access as Settings shows it.
#[tauri::command]
async fn mcp_status(
    access: State<'_, crate::mcp::AgentAccess>,
) -> Result<crate::mcp::AgentAccessStatus, String> {
    Ok(access.status().await)
}

/// Turn agent access on or off. Off stops the listener at once.
#[tauri::command]
async fn mcp_set_enabled(
    access: State<'_, crate::mcp::AgentAccess>,
    enabled: bool,
) -> Result<crate::mcp::AgentAccessStatus, String> {
    access.set_enabled(enabled).await.map_err(|e| e.to_string())
}

/// Move agent access to another port.
#[tauri::command]
async fn mcp_set_port(
    access: State<'_, crate::mcp::AgentAccess>,
    port: u16,
) -> Result<crate::mcp::AgentAccessStatus, String> {
    access.set_port(port).await.map_err(|e| e.to_string())
}

/// Replace the token, cutting every client off.
#[tauri::command]
async fn mcp_regenerate_token(
    access: State<'_, crate::mcp::AgentAccess>,
) -> Result<crate::mcp::AgentAccessStatus, String> {
    access.regenerate_token().await.map_err(|e| e.to_string())
}

/// The sync requests still waiting for the window's answer. The window calls
/// this once it is listening, to answer any request emitted before then:
/// Tauri does not replay events (see `WindowSync`).
#[tauri::command]
async fn desktop_pending_syncs(
    sync: State<'_, Arc<crate::ops::desktop_sync::WindowSync>>,
) -> Result<Vec<crate::ops::desktop_sync::PendingSync>, String> {
    Ok(sync.pending())
}

/// The window's answer to a `desktop_sync_project` request: the project is
/// loaded and every subscription has settled, or loading failed. An answer
/// for a request nobody waits for any more is ignored.
#[tauri::command]
async fn desktop_project_synced(
    sync: State<'_, Arc<crate::ops::desktop_sync::WindowSync>>,
    request_id: String,
    result: crate::ops::desktop_sync::SyncAck,
) -> Result<(), String> {
    let request_id = parse_uuid(&request_id).map_err(|e| e.to_string())?;
    sync.acknowledge(request_id, result);
    Ok(())
}

#[tauri::command]
async fn remove_agent(state: State<'_, AppState>, agent_id: String) -> Result<(), String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    remove_agent_impl(state.inner(), id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_agent(
    state: State<'_, AppState>,
    agent_id: String,
    new_name: String,
) -> Result<AgentRecord, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    rename_agent_impl(state.inner(), id, &new_name).map_err(|e| e.to_string())
}

#[tauri::command]
async fn attach_agent(
    state: State<'_, AppState>,
    name: String,
    harness: HarnessKind,
    existing_session_id: String,
) -> Result<AgentRecord, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    attach_agent_impl(state.inner(), &name, harness, &existing_session_id, &home)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn reorder_agents(
    state: State<'_, AppState>,
    project_id: String,
    agent_ids: Vec<String>,
) -> Result<Vec<AgentRecord>, String> {
    let pid = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    let ids = agent_ids
        .iter()
        .map(|s| parse_uuid(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    reorder_agents_impl(state.inner(), pid, &ids).map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_project_agents_readonly(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<AgentRecord>, ActivationCommandError> {
    let pid = parse_uuid(&project_id).map_err(ActivationCommandError::from)?;
    crate::commands::list_project_agents_readonly_impl(state.inner(), pid)
        .map_err(ActivationCommandError::from)
}

#[tauri::command]
async fn list_agents(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<Vec<AgentRecord>, ActivationCommandError> {
    let pid = match project_id {
        Some(s) => Some(parse_uuid(&s).map_err(ActivationCommandError::from)?),
        None => None,
    };
    list_agents_impl(state.inner(), pid).map_err(ActivationCommandError::from)
}

#[tauri::command]
async fn search_project_files(
    state: State<'_, AppState>,
    project_id: String,
    query: String,
    limit: usize,
) -> Result<Vec<String>, String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    let root = search_project_files_root_impl(state.inner(), id).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || search_project_files_in_root(&root, &query, limit))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_message(
    state: State<'_, AppState>,
    request: commands::DesktopSend,
    results: tauri::ipc::Channel<commands::DesktopSendResult>,
) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let mut accepted = false;
    commands::submit_desktop_send(state.inner(), &request, &home, |result| {
        if result.outcome.is_ok() && !accepted {
            accepted = true;
            request_notification_authorization(state.inner());
        }
        let _ = results.send(result);
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
async fn compact_agent(
    state: State<'_, AppState>,
    agent_id: String,
    send_id: String,
) -> Result<String, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    // Minted by the frontend, like a send's, so the pending row can be cancelled
    // through `cancel_send` before any `TurnStart` carries the id back.
    let sid = parse_uuid(&send_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let message_id = compact_agent_impl(state.inner(), id, sid, &home)
        .await
        .map_err(|e| e.to_string())?;
    Ok(message_id.to_string())
}

#[tauri::command]
async fn context_report_agent(
    state: State<'_, AppState>,
    agent_id: String,
    send_id: String,
) -> Result<String, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    // Minted by the frontend, like a send's, so a queued report can be cancelled
    // through `cancel_send` before any `TurnStart` carries the id back.
    let sid = parse_uuid(&send_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let message_id = context_report_agent_impl(state.inner(), id, sid, &home)
        .await
        .map_err(|e| e.to_string())?;
    Ok(message_id.to_string())
}

#[tauri::command]
async fn stage_attachment(
    state: State<'_, AppState>,
    project_id: String,
    source_path: String,
) -> Result<StagedAttachment, String> {
    let pid = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    // Copies the dropped file under the project's attachments dir (on the
    // blocking pool) and returns the staged absolute path the frontend stores on
    // the chip and later sends.
    stage_attachment_impl(state.inner(), pid, Path::new(&source_path))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stage_pasted_text(
    state: State<'_, AppState>,
    project_id: String,
    name: String,
    text: String,
) -> Result<StagedAttachment, String> {
    let pid = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    stage_pasted_text_impl(state.inner(), pid, name, text)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn existing_attachment_paths(
    state: State<'_, AppState>,
    project_id: String,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let pid = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    existing_attachment_paths_impl(state.inner(), pid, paths).map_err(|e| e.to_string())
}

/// No frontend caller today. Wiring one makes it a path by which a queued send
/// leaves the queue, and the frontend's live user row for that send carries a
/// `pending` flag that every such path must settle or drop — see the flag's doc
/// on the user `Turn` in `desktop/src/lib/state/types.ts`.
#[tauri::command]
async fn remove_queued_message(
    state: State<'_, AppState>,
    agent_id: String,
    message_id: String,
) -> Result<RemovedQueued, String> {
    let aid = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    let mid = parse_uuid(&message_id).map_err(|e| e.to_string())?;
    let removed = remove_queued_message_impl(state.inner(), aid, mid)
        .await
        .map_err(|e| e.to_string())?;
    Ok(RemovedQueued {
        agent_id: removed.agent_id.to_string(),
        send_id: removed.send_id.to_string(),
        prompt: removed.prompt,
        attachments: removed.attachments,
    })
}

/// Wire result of `remove_queued_message` — the removed message's payload, so
/// the compose bar can restore the text and attachment chips the user had queued.
#[derive(serde::Serialize)]
struct RemovedQueued {
    agent_id: String,
    send_id: String,
    prompt: String,
    attachments: Vec<Attachment>,
}

#[tauri::command]
async fn cancel_turn(state: State<'_, AppState>, agent_id: String) -> Result<(), String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    // Idempotent stop — the dispatcher no-ops if there's nothing to cancel.
    // The synthesized `Cancelled` terminal + return-to-idle flow back to the
    // frontend over the per-agent event channel, so the command just acks.
    cancel_turn_impl(state.inner(), id);
    Ok(())
}

#[tauri::command]
async fn cancel_agent(state: State<'_, AppState>, agent_id: String) -> Result<(), String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    // Idempotent "stop agent": cancels the in-flight turn + clears the backlog.
    // The synthesized `Cancelled` terminal flows back over the event channel and
    // the dropped queued items are resolved by the frontend's optimistic
    // cleanup, so the command just acks.
    cancel_agent_impl(state.inner(), id);
    Ok(())
}

#[tauri::command]
async fn cancel_send(
    state: State<'_, AppState>,
    send_id: String,
    recipients: Vec<String>,
) -> Result<(), String> {
    let sid = parse_uuid(&send_id).map_err(|e| e.to_string())?;
    let agent_ids = recipients
        .iter()
        .map(|r| parse_uuid(r))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    // Send-scoped, idempotent stop — each recipient's actor decides whether its
    // current turn belongs to this send; the synthesized `Cancelled` terminals
    // flow back over the per-agent event channels, so the command just acks.
    cancel_send_impl(state.inner(), sid, &agent_ids);
    Ok(())
}

#[tauri::command]
async fn forward_message(
    state: State<'_, AppState>,
    body: String,
    sources: Vec<crate::commands::ForwardSourceRef>,
    forward_id: String,
    project_id: String,
    archive_revision: u64,
) -> Result<ForwardOutcome, String> {
    let fid = parse_uuid(&forward_id).map_err(|e| e.to_string())?;
    let recipient = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    admission::check(state.inner(), recipient, Some(archive_revision))
        .map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    // Long-lived by design: the call stays open while the held forward waits for
    // its sources to finish, then resolves the composed body (or invalidate /
    // cancel). The frontend dispatches the body; `cancel_forward` (below)
    // interrupts the wait out of band.
    forward_message_impl(state.inner(), body, sources, fid, &home, recipient)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn forward_prompt(
    state: State<'_, AppState>,
    provider: String,
    name: String,
    typed_args: std::collections::BTreeMap<String, String>,
    forward_args: Vec<ForwardArg>,
    appended_text: String,
    appended_sources: Vec<crate::commands::ForwardSourceRef>,
    forward_id: String,
    project_id: String,
    archive_revision: u64,
) -> Result<ForwardOutcome, String> {
    let fid = parse_uuid(&forward_id).map_err(|e| e.to_string())?;
    let recipient = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    admission::check(state.inner(), recipient, Some(archive_revision))
        .map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    // Long-lived by design (like `forward_message`): holds for every field's
    // sources (arguments + appended text), then resolves the rendered + appended
    // body (or invalidate / cancel). The frontend dispatches the body;
    // `cancel_forward` interrupts the hold.
    forward_prompt_impl(
        state.inner(),
        provider,
        name,
        typed_args,
        forward_args,
        appended_text,
        appended_sources,
        fid,
        &home,
        recipient,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn cancel_forward(state: State<'_, AppState>, forward_id: String) -> Result<(), String> {
    let fid = parse_uuid(&forward_id).map_err(|e| e.to_string())?;
    // Idempotent: fires the held forward's cancel token if it's still in flight,
    // a no-op once it has settled. The open `forward_message` call observes the
    // token and returns `Cancelled`.
    cancel_forward_impl(state.inner(), fid);
    Ok(())
}

#[tauri::command]
async fn agent_session_info(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<AgentSessionInfo, String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    agent_session_info_impl(state.inner(), id, &home).map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_session_file(
    state: State<'_, AppState>,
    agent_id: String,
    as_copy: bool,
) -> Result<(), String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let info = agent_session_info_impl(state.inner(), id, &home).map_err(|e| e.to_string())?;
    let Some(path) = info.session_file else {
        return Err("this agent has no session file yet".to_owned());
    };
    let target = tauri::async_runtime::spawn_blocking(move || {
        session_file_for_editor(PathBuf::from(path), as_copy)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    // `.jsonl` has no default macOS app handler, so a plain open fails
    // (kLSApplicationNotFoundErr). `open -t` forces the default *text* editor,
    // and `open -f` opens text read from stdin there, as a temporary file macOS
    // creates. macOS-specific, which is fine — Switchboard is macOS-only in v1.
    match target {
        SessionFileForEditor::File(path) => {
            let status = tokio::process::Command::new("open")
                .arg("-t")
                .arg(&path)
                .status()
                .await
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "`open -t` failed for {} (exit {status})",
                    path.display()
                ))
            }
        }
        SessionFileForEditor::Text(text) => {
            let mut child = tokio::process::Command::new("open")
                .arg("-f")
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            // Dropped at the end of this block, which closes stdin: `open -f`
            // reads until end of input.
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(text.as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let status = child.wait().await.map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "`open -f` failed for the copy of the session file (exit {status})"
                ))
            }
        }
    }
}

#[tauri::command]
async fn resume_agent_in_terminal(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<(), String> {
    let id = parse_uuid(&agent_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let argv = resume_agent_in_terminal_impl(state.inner(), id, &home)
        .await
        .map_err(|e| e.to_string())?;
    run_open_argv(argv).await
}

#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    open_validated_external_url(&url).await
}

/// Open `url` with macOS `open` after gating it through
/// [`validate_external_url`]. Shared by the `open_external_url` command
/// (markdown links) and the OAuth sign-in browser opener.
async fn open_validated_external_url(url: &str) -> Result<(), String> {
    validate_external_url(url)?;
    let status = tokio::process::Command::new("open")
        .arg(url)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`open` failed for {url} (exit {status})"))
    }
}

/// The injected side effect for `switchboard_prompts`' OAuth sign-in flow:
/// opens the authorization URL in the user's default browser through the same
/// validated opener as clicked links (`crates/prompts` stays Tauri-free and
/// never shells out itself).
struct SystemBrowserOpener;

#[async_trait::async_trait]
impl switchboard_prompts::BrowserOpener for SystemBrowserOpener {
    async fn open(&self, url: &str) -> Result<(), String> {
        open_validated_external_url(url).await
    }
}

/// Spawn a macOS opener argv (program in `argv[0]`, args in the rest) and map a
/// spawn failure / non-zero exit to a flat error string. Shared by the Git-view
/// open actions, which differ only in how they build the argv.
async fn run_open_argv(argv: Vec<String>) -> Result<(), String> {
    let (program, rest) = argv.split_first().ok_or("empty open command")?;
    let output = tokio::process::Command::new(program)
        .args(rest)
        .output()
        .await
        .map_err(|e| format!("failed to spawn `{program}`: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            Err(format!("`{program}` failed (exit {})", output.status))
        } else {
            Err(format!(
                "`{program}` failed (exit {}): {detail}",
                output.status
            ))
        }
    }
}

#[tauri::command]
async fn open_in_editor(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let editor = get_preferences_impl(state.inner()).editor_command;
    run_open_argv(editor_open_argv(editor.as_deref(), &path)).await
}

#[tauri::command]
async fn open_in_terminal(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let terminal = get_preferences_impl(state.inner()).terminal_app;
    run_open_argv(terminal_open_argv(&terminal, &path)).await
}

#[tauri::command]
async fn reveal_in_finder(path: String) -> Result<(), String> {
    run_open_argv(reveal_in_finder_argv(&path)).await
}

#[tauri::command]
async fn local_prompts_dir(state: State<'_, AppState>) -> Result<String, String> {
    local_prompts_dir_path(&state.prompts).map(|path| path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn open_local_prompts_dir(state: State<'_, AppState>) -> Result<(), String> {
    let path = local_prompts_dir_path(&state.prompts)?;
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    run_open_argv(vec!["open".to_owned(), path.to_string_lossy().into_owned()]).await
}

/// Copy a built-in prompt into the user's prompts folder as an owned, editable
/// file, then refresh the prompt cache so the copy appears. Returns the written
/// path. Errors (already-exists, write failure) surface to the caller.
#[tauri::command]
async fn copy_builtin_prompt(state: State<'_, AppState>, name: String) -> Result<String, String> {
    let prompts_dir = local_prompts_dir_path(&state.prompts)?;
    let written = copy_builtin_prompt_impl(&name, &prompts_dir).map_err(|e| e.to_string())?;
    let state = state.inner();
    sync_prompts_and_notify(state.prompts.clone(), Arc::clone(&state.emitter)).await;
    Ok(written.to_string_lossy().into_owned())
}

/// All workflows: the read-only built-in library (when `show_builtin_workflows` is on)
/// merged with the user-global workflows folder. User-global — the same set is
/// available from every project.
#[tauri::command]
async fn list_workflows(state: State<'_, AppState>) -> Result<Vec<WorkflowListing>, String> {
    Ok(list_workflows_impl(state.inner()))
}

/// Resolve a picked workflow's invocation form: declared inputs + auto-derived
/// user-fillable prompt-argument fields + a compatibility verdict. No `project_id`
/// — prompts are user-global. Resolved per-pick (not in `list_workflows`); an MCP
/// cache miss awaits or performs one coalesced sync before returning.
#[tauri::command]
async fn describe_workflow_form(
    state: State<'_, AppState>,
    name: String,
    is_builtin: bool,
) -> Result<WorkflowFormDescriptor, String> {
    describe_workflow_form_fresh_impl(state.inner(), &name, is_builtin)
        .await
        .map_err(|e| e.to_string())
}

/// Reclassify an open workflow after an independently initiated prompt sync.
/// Reads only the published cache/status snapshot and never starts another sync.
#[tauri::command]
async fn refresh_workflow_form_from_cache(
    state: State<'_, AppState>,
    name: String,
    is_builtin: bool,
) -> Result<WorkflowFormDescriptor, String> {
    describe_workflow_form_cache_only_impl(state.inner(), &name, is_builtin)
        .map_err(|e| e.to_string())
}

/// The shim's half of the forward merge: the HOME read, mirroring the
/// manual-forward shims, around `ops::workflow::merge_workflow_forwards`.
async fn merge_workflow_forwards(
    state: &AppState,
    inputs: &std::collections::BTreeMap<String, InputValue>,
    forward_sources: &std::collections::BTreeMap<String, Vec<crate::commands::ForwardSourceRef>>,
    recipient_project: switchboard_core::ProjectId,
) -> Result<std::collections::BTreeMap<String, InputValue>, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    crate::ops::workflow::merge_workflow_forwards(
        state,
        inputs,
        forward_sources,
        recipient_project,
        &home,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Validate a workflow invocation (capability gate + input/roster/prompt rules)
/// without launching it — drives the form's enable/disable + error display.
#[tauri::command]
async fn validate_workflow_invocation(
    state: State<'_, AppState>,
    project_id: ProjectId,
    name: String,
    is_builtin: bool,
    inputs: std::collections::BTreeMap<String, InputValue>,
    forward_sources: std::collections::BTreeMap<String, Vec<crate::commands::ForwardSourceRef>>,
) -> Result<(), String> {
    let effective =
        merge_workflow_forwards(state.inner(), &inputs, &forward_sources, project_id).await?;
    validate_workflow_invocation_impl(state.inner(), project_id, &name, is_builtin, &effective)
        .map_err(|e| e.to_string())
}

/// Validate + launch a workflow run on a background task, returning its run id.
#[tauri::command]
async fn invoke_workflow(
    state: State<'_, AppState>,
    project_id: ProjectId,
    archive_revision: u64,
    name: String,
    is_builtin: bool,
    inputs: std::collections::BTreeMap<String, InputValue>,
    forward_sources: std::collections::BTreeMap<String, Vec<crate::commands::ForwardSourceRef>>,
) -> Result<String, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let run_id = ops::workflow::run_desktop_workflow(
        state.inner(),
        ops::workflow::RunWorkflowRequest {
            project_id,
            name,
            is_builtin,
            inputs,
            forward_sources,
        },
        archive_revision,
        &home,
    )
    .await
    .map_err(|e| e.to_string())?;
    request_notification_authorization(state.inner());
    Ok(run_id.to_string())
}

/// Fire a running workflow's cancel token (no-op if it already finished).
#[tauri::command]
async fn cancel_workflow_run(state: State<'_, AppState>, run_id: Uuid) -> Result<(), String> {
    cancel_workflow_run_impl(state.inner(), run_id);
    Ok(())
}

/// Active + retained-failed + interrupted runs for a project (the run indicator).
#[tauri::command]
async fn list_workflow_runs(
    state: State<'_, AppState>,
    project_id: ProjectId,
) -> Result<Vec<WorkflowRunInfo>, String> {
    Ok(list_workflow_runs_impl(state.inner(), project_id))
}

/// Clear a failed or interrupted run's file (the Abandon action).
#[tauri::command]
async fn abandon_workflow_run(
    state: State<'_, AppState>,
    project_id: ProjectId,
    run_id: Uuid,
) -> Result<(), String> {
    abandon_workflow_run_impl(state.inner(), project_id, run_id).map_err(|e| e.to_string())
}

/// Copy a built-in workflow into the user-global `workflows/` folder as an owned,
/// editable file. Returns the written path; refuses to overwrite.
#[tauri::command]
async fn copy_builtin_workflow(state: State<'_, AppState>, name: String) -> Result<String, String> {
    let dir = user_workflows_dir(state.inner()).map_err(|e| e.to_string())?;
    let written = copy_builtin_workflow_impl(&name, &dir).map_err(|e| e.to_string())?;
    Ok(written.to_string_lossy().into_owned())
}

/// Open the user-global `workflows/` folder in Finder (mirrors the prompts-folder
/// action), creating it if needed.
#[tauri::command]
async fn open_workflows_dir(state: State<'_, AppState>) -> Result<(), String> {
    let dir = user_workflows_dir(state.inner()).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    run_open_argv(vec!["open".to_owned(), dir.to_string_lossy().into_owned()]).await
}

/// The user-global workflows folder path, for the Settings display.
#[tauri::command]
fn workflows_dir() -> Result<String, String> {
    workflows_dir_path()
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| "workflows are not available (no config directory)".to_owned())
}

#[tauri::command]
async fn open_worktree_file_difftool(
    state: State<'_, AppState>,
    worktree_path: String,
    file: String,
    change: ChangeKind,
) -> Result<(), String> {
    open_worktree_file_difftool_impl(state.inner(), &worktree_path, &file, change)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_commit_file_difftool(
    state: State<'_, AppState>,
    repo_root: String,
    oid: String,
    file: String,
) -> Result<(), String> {
    open_commit_file_difftool_impl(state.inner(), &repo_root, &oid, &file)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_branch_comparison_file_difftool(
    state: State<'_, AppState>,
    repo_root: String,
    worktree_path: Option<String>,
    merge_base_oid: String,
    head_oid: String,
    file: String,
    change: ChangeKind,
) -> Result<(), String> {
    open_branch_comparison_file_difftool_impl(
        state.inner(),
        &repo_root,
        worktree_path.as_deref(),
        &merge_base_oid,
        &head_oid,
        &file,
        change,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Reclaim a project's orphaned staged attachments. **Call once per project
/// open, after `open_project` and before `list_agents`** — see
/// `reclaim_project_attachments_impl` for why that ordering is what makes
/// deleting safe, and why a later call (or one from a reloaded webview) must not
/// and does not reclaim again.
#[tauri::command]
async fn reclaim_project_attachments(
    state: State<'_, AppState>,
    project_id: String,
    draft_attachments: Vec<String>,
) -> Result<(), String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    let drafts: Vec<std::path::PathBuf> = draft_attachments
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect();
    reclaim_project_attachments_impl(state.inner(), id, &drafts)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_project_conversation(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<ProjectConversation, String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    load_project_conversation_impl(state.inner(), id, &home)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn project_session_fingerprints(
    state: State<'_, AppState>,
    project_id: String,
) -> Result<Vec<AgentSessionFingerprint>, String> {
    let id = parse_uuid(&project_id).map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    project_session_fingerprints_impl(state.inner(), id, &home).map_err(|e| e.to_string())
}

/// Bridges the dispatcher's `EventEmitter` abstraction onto Tauri's
/// `AppHandle::emit`. Emit failures are logged — Tauri's `emit` returns
/// `Err` when payload serialization fails, which can't happen for our
/// `NormalizedEvent` payloads, so this is defensive.
struct AppHandleEmitter {
    app: tauri::AppHandle,
}

/// The production [`crate::ops::handle::AppStateHandle`]: a spawned send task
/// holds an `AppHandle` clone and reaches the managed state through it.
/// `State::inner` hands out a reference tied to the handle, so the borrow is
/// valid for as long as the task holds the handle.
impl crate::ops::handle::AppStateHandle for tauri::AppHandle {
    fn app_state(&self) -> &AppState {
        self.state::<AppState>().inner()
    }
}

impl EventEmitter for AppHandleEmitter {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        if let Err(e) = self.app.emit(name, payload) {
            tracing::warn!(event_name = name, error = %e, "tauri emit failed");
        }
    }
}

/// Reads `SWITCHBOARD_HARNESS` to decide which adapter triple to construct.
/// - Unset or `"claude"` → real adapters for all three harnesses.
/// - `"mock"` → all three adapters = `MockHarnessAdapter`.
/// - Any other value → panic (silent fall-through to default would be a footgun).
///
/// Returns `(claude_adapter, codex_adapter, antigravity_adapter,
/// spawns_real_harnesses)`. The flag rides along rather than being re-derived
/// later so the "is this a mock run" decision exists exactly once: the adapter
/// choice enforces it for every ordinary harness call, and the flag is what
/// lets the account-usage commands obey the same answer without going
/// through an adapter or asking the environment again.
/// All are constructed under "claude"/unset because the `match agent.harness`
/// routing in `send_message_impl` may dispatch to any at runtime; no
/// adapter's constructor performs a binary check, so missing CLIs only
/// surface at `check_*_binary` time, not at app startup.
// A 3-tuple of the same trait object reads as "complex" to clippy, but a
// named struct for a private one-call-site startup helper would be more
// ceremony than it's worth — the tuple is destructured immediately at the
// single call site in `run`.
#[allow(clippy::type_complexity)]
fn build_adapters() -> (
    Arc<dyn HarnessAdapter>,
    Arc<dyn HarnessAdapter>,
    Arc<dyn HarnessAdapter>,
    bool,
) {
    match std::env::var("SWITCHBOARD_HARNESS").as_deref() {
        Ok("mock") => {
            tracing::info!("SWITCHBOARD_HARNESS=mock — using MockHarnessAdapter for all harnesses");
            let mock: Arc<dyn HarnessAdapter> = Arc::new(MockHarnessAdapter::new());
            (Arc::clone(&mock), Arc::clone(&mock), mock, false)
        }
        Ok("claude") | Err(_) => (
            Arc::new(ClaudeCodeAdapter::new()),
            Arc::new(CodexAdapter::new()),
            Arc::new(AntigravityAdapter::new()),
            true,
        ),
        Ok(other) => panic!(
            "invalid SWITCHBOARD_HARNESS={other:?}; expected one of: claude, mock (or unset for default)"
        ),
    }
}

/// Resolve the user-global config directory — the single location that holds
/// `workspace.yaml`, the prompt `config.yaml`, and the default `prompts/` store.
/// `None` only when no home directory is resolvable, in which case user-global
/// persistence (workspace registry, prompt config) is disabled.
///
/// Release builds always resolve the OS config dir for `switchboard`, so the
/// installed app's state lives at one fixed, predictable location no env var can
/// move.
///
/// Debug builds resolve a separate dev directory so dev runs never read or
/// overwrite the installed app's state. `SWITCHBOARD_CONFIG_DIR` (set per port by
/// `make dev`) overrides the location outright; without it the fallback is a
/// shared `switchboard-dev`. The override is debug-only by construction — it
/// cannot relocate the installed app's data.
#[cfg(not(debug_assertions))]
fn config_dir() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("", "", "switchboard")
        .map(|dirs| dirs.config_dir().to_path_buf())
}

#[cfg(debug_assertions)]
fn config_dir() -> Option<std::path::PathBuf> {
    debug_config_dir(std::env::var_os("SWITCHBOARD_CONFIG_DIR"))
}

/// Pure decision behind the debug arm of [`config_dir`], split out so the
/// override mapping is testable without mutating process-global env (which is
/// `unsafe` and racy under edition 2024). An explicit override is used verbatim;
/// otherwise the shared `switchboard-dev` directory is the fallback.
#[cfg(debug_assertions)]
fn debug_config_dir(override_dir: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    if let Some(dir) = override_dir {
        return Some(std::path::PathBuf::from(dir));
    }
    directories::ProjectDirs::from("", "", "switchboard-dev")
        .map(|dirs| dirs.config_dir().to_path_buf())
}

/// Path to the user-global `workspace.yaml` (archived-project view-state).
fn workspace_config_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("workspace.yaml"))
}

#[cfg(target_os = "macos")]
fn window_geometry_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("window.yaml"))
}

#[cfg(target_os = "macos")]
fn update_restart_marker_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| crate::update::restart_marker::path(&dir))
}

/// Root of the user-global project store (`<config-dir>/store/`).
///
/// A **subdirectory** rather than the config dir itself: the store owns its
/// root — it inspects it to decide whether a missing version marker means a
/// fresh install or a damaged store — and sharing that root with `config.yaml`,
/// `workspace.yaml`, and `git-view.yaml` would put unrelated files inside the
/// thing it reasons about. Follows the same `config_dir()` resolution as its
/// siblings, so the debug `SWITCHBOARD_CONFIG_DIR` override relocates the store
/// along with everything else and a dev build never touches the release store.
fn store_root_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("store"))
}

/// Root for the cross-**process** harness session locks
/// (`<lock-root>/locks/<key>.lock`).
///
/// **Deliberately not `config_dir()`, and not `cfg`-split.** Every sibling path
/// above resolves through `config_dir()`, which a debug build redirects so dev
/// runs never touch installed state — the right default for anything Switchboard
/// owns. These locks are the one exception: their whole purpose is to stop a dev
/// build and the installed app driving the *same harness session* concurrently,
/// and the harness's session files are shared between them whatever Switchboard's
/// config dir says. Inheriting dev isolation here would give both builds their
/// own lock directory, so neither would ever see the other's lock and the guard
/// would silently protect nothing. So: resolve the release location
/// unconditionally, in both build profiles.
///
/// Tests never call this — they inject a `TempDir` through `AppState`, because a
/// test that took a real lock here would contend with the developer's running
/// app.
fn session_lock_root() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("", "", "switchboard")
        .map(|dirs| dirs.config_dir().to_path_buf())
}

/// The Git-view tracked-repo registry (`git-view.yaml`) — a sibling of
/// `workspace.yaml` in the same user-global config dir, so both move together
/// (the debug `SWITCHBOARD_CONFIG_DIR` override relocates both at once).
fn git_registry_config_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("git-view.yaml"))
}

/// The harness quota snapshots (`usage.yaml`) — a sibling of `workspace.yaml` in
/// the same user-global config dir. User-global rather than per-project because a
/// quota belongs to the account the harness is logged into, so the newest reading
/// is the same fact whichever project is open (see `crate::harness_usage`).
fn harness_usage_config_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("usage.yaml"))
}

/// Personal preferences live in `config.yaml` — the **shared** personal-config
/// file that also holds the prompt providers. Each subsystem round-trips the
/// others' keys on write (see `preferences::save`), so they coexist in one file.
fn preferences_config_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("config.yaml"))
}

fn local_prompts_dir_path(
    prompts: &switchboard_prompts::PromptService,
) -> Result<std::path::PathBuf, String> {
    prompts
        .local_prompt_dirs()
        .into_iter()
        .next()
        .ok_or_else(|| "prompt providers are not configured (no config path)".to_owned())
}

/// The user-global workflows directory (`<config-dir>/workflows`). Workflows are
/// user-global — shared across every project — like local prompts, not scoped to
/// a working directory. `None` on an exotic host with no resolvable config dir.
fn workflows_dir_path() -> Option<std::path::PathBuf> {
    config_dir().map(|dir| dir.join("workflows"))
}

/// Build the prompt service from the user-global config dir. The pure
/// `crates/prompts` never touches `directories`; the app resolves and injects the
/// config path, default prompts dir, home, and the secret store. Built-in example
/// prompts come from the read-only library baked into the service — nothing is
/// written into the user's folder.
///
/// Release builds use one cached aggregate Keychain record; debug builds use a
/// dev-only plaintext file so rebuilds never trigger Keychain authorization.
///
/// `secrets` is the one store the app uses, shared with agent access: the
/// release store caches its Keychain record, so two instances would each
/// write over the other's changes.
fn build_prompt_service(
    secrets: Arc<dyn switchboard_prompts::SecretStore>,
) -> switchboard_prompts::PromptService {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    if let Some(dir) = config_dir() {
        let prompts_dir = dir.join("prompts");
        switchboard_prompts::PromptService::new(dir.join("config.yaml"), prompts_dir, home, secrets)
            .with_browser_opener(Arc::new(SystemBrowserOpener))
    } else {
        tracing::warn!("no home directory resolved — prompt providers disabled");
        switchboard_prompts::PromptService::disabled()
    }
}

/// Release builds use the OS keychain. **Debug builds use a plaintext file store**
/// in the dev config dir instead — an unsigned dev binary's signature changes on
/// every compile, so the macOS Keychain re-prompts on every credential read; the
/// file store sidesteps that. Dev-only tradeoff: the token sits in plaintext on
/// the developer's own machine.
#[cfg(not(debug_assertions))]
fn build_secret_store(_dir: &std::path::Path) -> Arc<dyn switchboard_prompts::SecretStore> {
    Arc::new(build_release_secret_store())
}

#[cfg(debug_assertions)]
fn build_secret_store(dir: &std::path::Path) -> Arc<dyn switchboard_prompts::SecretStore> {
    Arc::new(build_debug_secret_store(dir))
}

#[cfg(any(not(debug_assertions), test))]
fn build_release_secret_store() -> crate::secret_store::AggregateSecretStore {
    crate::secret_store::AggregateSecretStore::new(keyring_service())
}

#[cfg(debug_assertions)]
fn build_debug_secret_store(dir: &std::path::Path) -> crate::secret_store::FileSecretStore {
    crate::secret_store::FileSecretStore::new(dir.join("mcp-secrets.json"))
}

/// Keychain service name for the aggregate MCP credential record (release only
/// — debug uses the file store).
#[cfg(any(not(debug_assertions), test))]
fn keyring_service() -> &'static str {
    "switchboard"
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Attach the user-global persistence locations to a fresh `AppState`. Each is
/// independently optional: if a location can't be resolved (exotic host with no
/// home dir), that registry/preferences set stays in-memory only and its persist
/// is a no-op — safe because all three are convenience state, never load-bearing.
fn with_persistence_paths(state: AppState) -> AppState {
    // `workspace.yaml` — the cross-directory project registry.
    let state = if let Some(path) = workspace_config_path() {
        state.with_workspace(path)
    } else {
        tracing::warn!("no home directory resolved — workspace registry persistence disabled");
        state
    };
    // `git-view.yaml` — the Git-view tracked-repo registry.
    let state = if let Some(path) = git_registry_config_path() {
        state.with_git_registry(path)
    } else {
        state
    };
    // `usage.yaml` — the newest harness quota reading per harness.
    let state = if let Some(path) = harness_usage_config_path() {
        state.with_harness_usage(path)
    } else {
        state
    };
    // `config.yaml` — personal preferences.
    let state = if let Some(path) = preferences_config_path() {
        state.with_preferences(path)
    } else {
        state
    };
    // User-global workflows directory (`<config-dir>/workflows`).
    if let Some(dir) = workflows_dir_path() {
        state.with_workflows_dir(dir)
    } else {
        tracing::warn!("no config directory resolved — workflows disabled");
        state
    }
}

/// Whether a log event may be emitted, given its target and level — the
/// deterministic guard that keeps `rmcp`'s auth module from writing credential
/// material into logs. rmcp 3.13.0 debug-logs the **raw authorization code**
/// during the token exchange (`transport/auth.rs`,
/// `exchange_code_for_token_with_issuer`), which would violate this project's
/// never-log-credentials invariant the moment a user runs with debug logging
/// to file a bug report. Applied as a layer filter AND-composed with the
/// `EnvFilter`, so it holds regardless of `RUST_LOG` (an `EnvFilter` directive
/// could be out-precedenced by a user's own `rmcp=debug`). Scoped to the auth
/// module only: rmcp's transport and protocol debug output stays available for
/// diagnosing MCP connections.
/// Re-check the upstream module on any rmcp version bump.
fn rmcp_auth_log_allowed(target: &str, level: tracing::Level) -> bool {
    !(target.starts_with("rmcp::transport::auth") && level > tracing::Level::INFO)
}

/// The app's complete log subscriber: the credential-redaction filter
/// installed **registry-wide, ahead of every output layer**, then the
/// env-filtered fmt layer. `run()` and the redaction test both build the
/// subscriber through this one function (with only the writer substituted),
/// so the test exercises the production composition rather than a copy that
/// could drift — and any future output layer (a log file, telemetry) added
/// here inherits the redaction structurally instead of needing its own
/// filter.
fn build_log_subscriber<W>(
    env_filter: tracing_subscriber::EnvFilter,
    writer: W,
) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::filter_fn(|meta| {
            rmcp_auth_log_allowed(meta.target(), *meta.level())
        }))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_filter(env_filter),
        )
}

#[cfg(test)]
mod logging_tests {
    /// A `MakeWriter` capturing everything the fmt layer emits.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Capture {
            self.clone()
        }
    }

    #[test]
    fn rmcp_auth_debug_is_denied_even_when_the_env_requests_it() {
        // The bug-report scenario the redaction exists for: the user has
        // explicitly enabled rmcp debug logging. The subscriber must still
        // drop the auth module's debug output (rmcp logs the raw
        // authorization code there) while letting auth INFO and other rmcp
        // modules' debug output through. Built through the SAME constructor
        // `run()` uses — only the writer differs — so this exercises the
        // production composition, not a copy that could drift.
        let capture = Capture::default();
        let subscriber = super::build_log_subscriber(
            tracing_subscriber::EnvFilter::new("rmcp=debug"),
            capture.clone(),
        );
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "rmcp::transport::auth", "start exchange code for token: SECRET-AUTH-CODE");
            tracing::info!(target: "rmcp::transport::auth", "auth info line");
            tracing::debug!(target: "rmcp::transport::streamable_http_client", "transport debug line");
        });

        let logs = String::from_utf8(
            capture
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
        .unwrap();
        assert!(
            !logs.contains("SECRET-AUTH-CODE"),
            "auth-module debug output leaked: {logs}"
        );
        assert!(logs.contains("auth info line"), "{logs}");
        assert!(logs.contains("transport debug line"), "{logs}");
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "length is dominated by the flat `generate_handler!` command registry, which reads better as one list than split across helpers"
)]
pub fn run() {
    {
        use tracing_subscriber::util::SubscriberInitExt as _;
        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let _ = build_log_subscriber(env_filter, std::io::stdout).try_init();
    }

    let (claude_adapter, codex_adapter, antigravity_adapter, spawns_real_harnesses) =
        build_adapters();

    // In release builds, enforce single-instance: a second launch focuses the
    // existing window instead of spawning a rival process, keeping one
    // `workspace.yaml` writer and no cross-process clobber. Disabled in debug so
    // multiple dev instances (two worktrees, or `make dev` on two ports) can run
    // at once. Their isolation is launcher-provided, not structural: `make dev`
    // sets `SWITCHBOARD_CONFIG_DIR` per port so each resolves its own config dir
    // (see `workspace_config_path`). A debug build launched without it (bare
    // `cargo run`, IDE run button) falls back to the shared `switchboard-dev`
    // registry, so two such instances can last-writer-wins each other — accepted,
    // since it's atomic-write dev convenience state, never the installed app's data.
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(macos_menu).on_menu_event(|app, event| {
        if CLOSE_WINDOW_MENU_IDS.contains(&event.id().as_ref())
            && let Some(window) = app.get_webview_window("main")
        {
            save_main_window_geometry(app);
            let _ = window.hide();
        } else if event.id() == QUIT_MENU_ID
            && let Some(coordinator) = app.try_state::<crate::lifecycle::QuitCoordinator>()
            && coordinator.begin()
        {
            start_quit_confirmation(app.clone());
        }
    });
    #[cfg(not(debug_assertions))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        #[cfg(target_os = "macos")]
        show_main_window(app);
        #[cfg(not(target_os = "macos"))]
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }));
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(move |app| {
            let window_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|config| config.label == "main")
                .ok_or(tauri::Error::WindowNotFound)?;
            let mut window_builder = tauri::WebviewWindowBuilder::from_config(app, window_config)?;
            #[cfg(target_os = "macos")]
            if let Some(path) = window_geometry_path() {
                match window_geometry::startup_bounds(app.handle(), &path) {
                    Ok(Some(bounds)) => {
                        window_builder = window_builder
                            .inner_size(bounds.width, bounds.height)
                            .position(bounds.x, bounds.y);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "could not restore window bounds");
                    }
                }
            }
            let window = window_builder.build()?;
            window.show()?;
            #[cfg(target_os = "macos")]
            crate::update::restart_marker::bring_forward_after_update(
                update_restart_marker_path().as_deref(),
                std::env::current_exe().ok().as_deref(),
                crate::update::restart_marker::open_bundle,
            );
            // Resolve the login-shell PATH in the background, and tell the
            // frontend to re-probe once it lands. Both halves matter: a GUI
            // launch inherits a PATH too minimal to find any harness CLI, and
            // nothing waits for the capture — so without the event, a probe
            // that raced startup would keep its provisional answer until the
            // user happened to focus the window.
            // Subscriber first, then the warm-up that starts the capture: a
            // `watch` receiver only observes changes made after it subscribes,
            // so warming first races the capture completing before anyone is
            // listening. (`spawn_path_resolved_emitter` is also written to be
            // order-independent — belt as well as braces, because this is the
            // second time this exact race has appeared in this change.)
            spawn_path_resolved_emitter(app.handle().clone());
            switchboard_harness::subprocess::warm_path_cache();

            // Wrap the base emitter so any in-flight agent turn holds the OS
            // wake lock; the decorator counts `turn_start`/`turn_end` across
            // all agents. The same lock goes into the state below so workflow
            // runs can hold it between their turns.
            let wake_lock =
                wake_lock::WakeLock::new(wake_lock::KeepAwakeInhibitor::new(), wake_lock::ThreadTimer);
            let base_emitter: Arc<dyn EventEmitter> = Arc::new(AppHandleEmitter {
                app: app.handle().clone(),
            });
            let emitter: Arc<dyn EventEmitter> =
                Arc::new(WakeLockEmitter::new(base_emitter, wake_lock.clone()));
            // The store is required, so both failures abort startup rather than
            // degrading: with no store the app would accept project creation
            // and silently lose it. Contrast the `Option<PathBuf>` persistence
            // paths below, which guard convenience state.
            let Some(store_root) = store_root_path() else {
                abort_startup(
                    app.handle(),
                    "No configuration directory could be resolved, so Switchboard cannot locate its project store.",
                );
            };
            let store = match switchboard_core::Store::open(&store_root) {
                Ok(store) => store,
                Err(e) => abort_startup(
                    app.handle(),
                    &format!(
                        "Switchboard can't open its project store at {}.\n\n{e}",
                        store_root.display()
                    ),
                ),
            };
            // Also required, and aborts for the same reason: without a lock root
            // every turn would refuse (fail-closed), which is worse than not
            // starting and much harder to diagnose.
            let Some(lock_root) = session_lock_root() else {
                abort_startup(
                    app.handle(),
                    "No configuration directory could be resolved, so Switchboard cannot locate its session lock root.",
                );
            };
            let state = AppState::new(
                Arc::clone(&claude_adapter),
                Arc::clone(&codex_adapter),
                Arc::clone(&antigravity_adapter),
                emitter,
                store,
                lock_root,
            );
            let state = state.with_real_harnesses(spawns_real_harnesses);
            let state = state.with_wake_lock(wake_lock);
            // Attach all user-global persistence locations (workspace.yaml,
            // git-view.yaml, config.yaml) — see `with_persistence_paths`.
            let state = with_persistence_paths(state);
            // The window end of the sync a turn-starting operation runs, and of
            // the change notifications. Its own emitter rather than the turn
            // chain's: these are app-level events, and nothing in that chain
            // (the wake lock, the send ledger) has a reason to see them.
            let window_sync = Arc::new(crate::ops::desktop_sync::WindowSync::new(Arc::new(
                AppHandleEmitter {
                    app: app.handle().clone(),
                },
            )));
            let state = state.with_desktop_sync(Arc::clone(&window_sync)
                as Arc<dyn crate::ops::desktop_sync::DesktopSync>);
            app.manage(window_sync);
            // One secret store for the whole app (see `build_prompt_service`).
            // With no config directory nothing persists, so a session-only
            // store keeps agent access usable until quit.
            let secrets: Arc<dyn switchboard_prompts::SecretStore> = match config_dir() {
                Some(dir) => build_secret_store(&dir),
                None => Arc::new(switchboard_prompts::InMemorySecretStore::new()),
            };
            // Resolve and inject the user-global prompt config + default prompts
            // store. Built-in example prompts are baked into the service as a
            // read-only library — nothing is written into the user's folder.
            let prompts = build_prompt_service(Arc::clone(&secrets));
            spawn_prompt_resolution_change_notifications(&prompts, Arc::clone(&state.emitter));
            // Warm the prompt cache in the background so a slow/cold MCP server
            // never blocks startup. `PromptService` is cheaply cloneable and
            // shares its cache `Arc`, so the clone the task syncs is the same
            // cache the managed state reads.
            tauri::async_runtime::spawn(sync_prompts_and_notify(
                prompts.clone(),
                Arc::clone(&state.emitter),
            ));
            let state = state.with_prompts(prompts);
            // Fire OS notifications for run/send terminals. The notifier owns the
            // whole suppression policy — window focus today, the user preference
            // once one exists — so no caller has to reason about it. The closure
            // is `true` because there is no preference to consult yet; it stays a
            // closure so the value is read per call rather than captured, which is
            // what lets a future toggle take effect without a restart.
            let focus_handle = app.handle().clone();
            let viewed_handle = app.handle().clone();
            let prefs_handle = app.handle().clone();
            let delivery_gate = Arc::clone(&state.notification_gate);
            let state = state.with_notifier(Arc::new(crate::notification::GatedNotifier::new(
                Arc::new(crate::notification::UserNotificationDelivery::new(
                    delivery_gate,
                )),
                // `None` means "couldn't read the window state"; the notifier
                // decides what that implies, not this call site.
                Arc::new(move || {
                    focus_handle
                        .get_webview_window("main")
                        .and_then(|w| w.is_focused().ok())
                }),
                // What is actually rendered — not `active_project_id`, which
                // stays set while the user is in Settings or the Git view and
                // would wrongly suppress the last-selected project's completion.
                Arc::new(move || {
                    viewed_handle
                        .try_state::<AppState>()
                        .and_then(|state| crate::state::lock(&state.visible_project).project_id)
                }),
                // Read per call, not captured: a toggle in Settings takes effect on
                // the next notification rather than the next launch. Resolved
                // through the handle because the notifier is built before the
                // state is managed; the closure only ever runs after startup.
                Arc::new(move || {
                    prefs_handle.try_state::<AppState>().map_or(
                        crate::notification::NotifyPrefs {
                            enabled: true,
                            while_focused: false,
                        },
                        |state| {
                            let p = crate::commands::get_preferences_impl(&state);
                            crate::notification::NotifyPrefs {
                                enabled: p.notify_on_completion,
                                while_focused: p.notify_while_focused,
                            }
                        },
                    )
                }),
            )));
            // Cold start: open a `Directory` handle for every workspace entry so
            // restored directories report `available: true` and participate in
            // the cross-harness session-id collision scan. Unopenable
            // directories (unmounted/moved) are skipped and stay unavailable.
            app.manage(crate::lifecycle::QuitCoordinator::new());
            app.manage(state);
            // A failure here aborts the start, so a release whose updater
            // config is broken fails the release workflow's launch check.
            #[cfg(target_os = "macos")]
            {
                let source = match crate::update::source_for(app) {
                    Ok(source) => source,
                    Err(error) => abort_startup(
                        app.handle(),
                        &format!("Switchboard can't set up updates.\n\n{error}"),
                    ),
                };
                let events = app.handle().clone();
                let updates = crate::update::Updates::new(
                    source,
                    app.package_info().version.to_string(),
                    move |event| {
                        if let Err(error) =
                            events.emit(crate::update::UPDATE_STATE_CHANGED_EVENT, event)
                        {
                            tracing::warn!(%error, "could not emit the update state");
                        }
                    },
                );
                crate::update::spawn_schedule(&updates);
                app.manage(updates);
            }
            // Agent access reaches the state through the handle per request,
            // so it is built after the state is managed. It listens now only
            // if the user left it on; a port in use shows in Settings rather
            // than failing the start.
            let access = crate::mcp::AgentAccess::new(
                config_dir().map(|dir| dir.join("config.yaml")),
                secrets,
                Arc::new(app.handle().clone()),
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_default(),
            );
            app.manage(access);
            let resume_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                resume_handle
                    .state::<crate::mcp::AgentAccess>()
                    .resume()
                    .await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            check_claude_binary,
            check_codex_binary,
            check_codex_auth,
            read_codex_account_usage,
            read_antigravity_account_usage,
            check_antigravity_binary,
            check_antigravity_auth,
            check_claude_auth,
            get_harness_install_status,
            recheck_harness_installs,
            await_harness_path,
            pick_directory,
            set_project_directory,
            list_projects,
            archived_project_activity,
            list_message_pins,
            set_message_pin,
            remove_message_pins,
            migrate_message_pin,
            workspace_status,
            add_tracked_repo,
            remove_tracked_repo,
            list_tracked_repos,
            read_tracked_repo,
            fetch_repo,
            changed_files,
            file_diff,
            branch_commits,
            commit_changed_files,
            commit_file_diff,
            branch_comparison,
            branch_comparison_file_diff,
            open_worktree_file_difftool,
            open_commit_file_difftool,
            open_branch_comparison_file_difftool,
            get_preferences,
            set_preferences,
            get_harness_usage,
            set_harness_usage,
            notification_availability,
            set_visible_project,
            notify,
            list_prompts,
            resolve_saved_prompt,
            resolve_saved_prompt_fresh,
            render_prompt,
            get_prompt_source,
            sync_prompts,
            list_mcp_providers,
            add_mcp_provider,
            remove_mcp_provider,
            sign_in_mcp_provider,
            sign_out_mcp_provider,
            test_saved_mcp_provider,
            test_mcp_connection,
            local_prompts_dir,
            open_local_prompts_dir,
            copy_builtin_prompt,
            list_workflows,
            describe_workflow_form,
            refresh_workflow_form_from_cache,
            validate_workflow_invocation,
            invoke_workflow,
            cancel_workflow_run,
            list_workflow_runs,
            abandon_workflow_run,
            copy_builtin_workflow,
            open_workflows_dir,
            workflows_dir,
            create_project,
            rename_project,
            delete_project,
            set_project_archived,
            open_project,
            set_active_project,
            create_agent,
            fork_agent,
            fork_and_send,
            remove_agent,
            rename_agent,
            set_agent_selection,
            desktop_project_synced,
            desktop_pending_syncs,
            mcp_status,
            mcp_set_enabled,
            mcp_set_port,
            mcp_regenerate_token,
            reorder_agents,
            attach_agent,
            list_agents,
            list_project_agents_readonly,
            search_project_files,
            send_message,
            compact_agent,
            context_report_agent,
            stage_attachment,
            stage_pasted_text,
            existing_attachment_paths,
            remove_queued_message,
            cancel_turn,
            cancel_agent,
            cancel_send,
            forward_message,
            forward_prompt,
            cancel_forward,
            agent_session_info,
            resume_agent_in_terminal,
            open_session_file,
            open_external_url,
            open_in_editor,
            open_in_terminal,
            reveal_in_finder,
            load_project_conversation,
            reclaim_project_attachments,
            project_session_fingerprints,
            #[cfg(target_os = "macos")]
            get_update_state,
            #[cfg(target_os = "macos")]
            check_for_update,
            #[cfg(target_os = "macos")]
            install_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    #[cfg(target_os = "macos")]
    builder.run(handle_macos_run_event);
    #[cfg(not(target_os = "macos"))]
    builder.run(|_, _| {});
}

/// The webview's asset-protocol allowlist is a JSON string in `tauri.conf.json`
/// with no compile-time relationship to the paths it is supposed to authorize.
/// When the store layout moved, the glob kept pointing at the old per-directory
/// path and every attachment thumbnail rendered broken — with nothing failing,
/// because every frontend test mocks `convertFileSrc` and the Rust live tests
/// prove the *agent* can read the file, not the webview.
///
/// These tests close that: they build an attachment path the way production
/// does and match it against the glob the shipped config actually contains.
///
/// **They match the glob, not the whole production predicate.** Tauri's
/// `is_allowed` canonicalizes (resolving symlinks) before matching and denies
/// outright if that fails — so these synthetic paths, which do not exist, would
/// be rejected by the real check regardless of the pattern. That is the right
/// scope for what is being pinned here (does the shipped glob describe the
/// shipped layout), but it is not end-to-end coverage of the asset protocol.
///
/// A consequence of that canonicalization worth stating where the scope is
/// chosen: matching happens on the *canonical* path, so a store root that
/// canonicalizes to a location without a matching component — the config or
/// store directory itself symlinked into a differently-named path — loses
/// thumbnails, in any build profile. (An earlier note called this
/// developer-only, which understated it, and a proposed correction blamed a
/// symlinked home, which is wrong: that changes the prefix, which the leading
/// `**` absorbs, and leaves the named component intact.)
#[cfg(test)]
mod asset_scope_tests {
    use glob::Pattern;
    use switchboard_core::Store;
    use tempfile::TempDir;

    /// The `scope` array from the config the app ships with.
    fn shipped_scope() -> Vec<String> {
        let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json"))
            .expect("tauri.conf.json is next to Cargo.toml");
        let conf: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        conf["app"]["security"]["assetProtocol"]["scope"]
            .as_array()
            .expect("assetProtocol.scope is an array")
            .iter()
            .map(|v| v.as_str().expect("scope entries are strings").to_owned())
            .collect()
    }

    /// **Tauri's match options, not the crate defaults.** `glob`'s default
    /// `require_literal_separator` is `false`, which lets `*` cross path
    /// separators — so matching with the defaults tests looser semantics than the
    /// webview actually enforces, and a test that does is worse than none: it
    /// reports safe for a scope that is not, and misses layout drift the shipped
    /// matcher would catch. Tauri sets `require_literal_separator: true`
    /// deliberately, under a security advisory (GHSA-6mv3-wm7j-h4w5), and
    /// `require_literal_leading_dot: true` on unix so dotfiles are not exposed by
    /// default. Mirror both. Re-check this against `tauri::scope::fs` on a Tauri
    /// major bump.
    fn tauri_match_options() -> glob::MatchOptions {
        glob::MatchOptions {
            require_literal_separator: true,
            require_literal_leading_dot: cfg!(unix),
            ..glob::MatchOptions::default()
        }
    }

    fn is_allowed(path: &std::path::Path) -> bool {
        shipped_scope().iter().any(|p| {
            Pattern::new(p)
                .expect("valid glob")
                .matches_path_with(path, tauri_match_options())
        })
    }

    /// The store-relative shape of an attachment path, derived from the real
    /// layout code rather than written out — so a change to where attachments
    /// live reaches this test instead of only reaching users.
    fn attachment_below(store_root: &std::path::Path) -> std::path::PathBuf {
        let tmp = TempDir::new().expect("temp store");
        let cwd = TempDir::new().expect("temp working directory");
        let probe = Store::open(tmp.path()).expect("open temp store");
        let project = probe
            .create_project(cwd.path(), "probe")
            .expect("create a project");
        // Through `Project::attachments_dir()` rather than a literal: renaming
        // the layout constant must reach this test, since that rename breaks
        // thumbnails and nothing else would notice.
        let relative = project
            .attachments_dir()
            .strip_prefix(tmp.path())
            .expect("attachments live below the store root")
            .to_path_buf();
        store_root.join(relative).join("shot.png")
    }

    #[test]
    fn the_asset_scope_authorizes_release_attachment_paths() {
        let config = directories::ProjectDirs::from("", "", "switchboard")
            .expect("a config dir resolves on any supported host");
        let path = attachment_below(&config.config_dir().join("store"));
        assert!(
            is_allowed(&path),
            "the shipped asset scope does not authorize {}, so every attachment \
             thumbnail renders broken in the installed app",
            path.display()
        );
    }

    #[test]
    fn the_asset_scope_authorizes_dev_attachment_paths() {
        // `make dev` points `SWITCHBOARD_CONFIG_DIR` at
        // `<app support>/switchboard-dev[-<port>]`, and a bare `cargo run` falls
        // back to `switchboard-dev`. Both must be authorized or thumbnails break
        // for every developer while working in the installed app.
        let base = directories::ProjectDirs::from("", "", "switchboard")
            .expect("a config dir resolves on any supported host")
            .config_dir()
            .parent()
            .expect("the config dir has a parent")
            .to_path_buf();
        for name in ["switchboard-dev", "switchboard-dev-1420"] {
            let path = attachment_below(&base.join(name).join("store"));
            assert!(
                is_allowed(&path),
                "the shipped asset scope does not authorize the {name} dev root: {}",
                path.display()
            );
        }
    }

    #[test]
    fn the_asset_scope_matching_requires_literal_separators() {
        // **Pins the option, not the glob.** Every other case here behaves
        // identically under Tauri's strict options and `glob`'s loose defaults,
        // because each is missing a *literal* segment no wildcard can supply. So
        // the setting the module depends on — and whose absence let a wrong glob
        // pass in the first place — was itself unenforced.
        //
        // These two are the exception: each needs a wildcard to swallow a `/`.
        // Strict rejects them; loose accepts them. Swap `tauri_match_options()`
        // for `MatchOptions::default()` and only these fail.
        for path in [
            // `switchboard-dev*` would have to span two components.
            "/Users/x/Library/Application Support/switchboard-dev/other/store/projects/abc/attachments/shot.png",
            // The project-id `*` would have to span two components.
            "/Users/x/Library/Application Support/switchboard/store/projects/a/b/attachments/shot.png",
        ] {
            assert!(
                !is_allowed(std::path::Path::new(path)),
                "a wildcard crossed a path separator — the match options are no \
                 longer Tauri's, and the scope is looser than it reads: {path}"
            );
        }
    }

    #[test]
    fn the_asset_scope_does_not_authorize_unrelated_files() {
        // The glob leads with `**`, so it is worth pinning that it still requires
        // the whole `switchboard*/store/projects/*/attachments/` shape rather
        // than matching anything that merely ends in a file.
        for path in [
            "/Users/someone/Documents/taxes.pdf",
            "/Users/someone/Library/Application Support/switchboard/store/store.yaml",
            "/Users/someone/Library/Application Support/switchboard/store/projects/abc/journal.jsonl",
            // Prefix-adjacent roots the old `switchboard*` glob authorized.
            "/Users/someone/Library/Application Support/switchboard-backup/store/projects/abc/attachments/shot.png",
            "/Users/someone/Library/Application Support/switchboard-demo/store/projects/abc/attachments/shot.png",
            "/Users/someone/Library/Application Support/switchboard-dev-backup/store/projects/abc/attachments/shot.png",
        ] {
            assert!(
                !is_allowed(std::path::Path::new(path)),
                "the asset scope must not authorize {path}"
            );
        }
    }
}

// Gated on `debug_assertions` because `debug_config_dir` exists only in debug
// builds; `cargo test --release` turns those off and the symbol away.
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{
        ActivationCommandError, build_debug_secret_store, build_release_secret_store,
        debug_config_dir, local_prompts_dir_path, run_open_argv, session_lock_root,
    };
    use crate::error::AppError;
    use std::path::PathBuf;
    use std::sync::Arc;
    use switchboard_prompts::{InMemorySecretStore, PromptService};
    use tempfile::TempDir;
    use uuid::Uuid;

    #[tokio::test]
    async fn prompt_creation_uses_the_first_scanned_folder() {
        for custom in [false, true] {
            let root = TempDir::new().unwrap();
            let default = root.path().join("prompts");
            let first = root.path().join("first");
            let second = root.path().join("second");
            let config = root.path().join("config.yaml");
            if custom {
                std::fs::write(
                    &config,
                    format!(
                        "local_prompt_dirs:\n  - {}\n  - {}\n",
                        first.display(),
                        second.display()
                    ),
                )
                .unwrap();
            }
            let service = PromptService::new(
                config,
                default.clone(),
                None,
                Arc::new(InMemorySecretStore::new()),
            );
            let advertised = local_prompts_dir_path(&service).unwrap();
            assert_eq!(advertised, if custom { first } else { default.clone() });
            let written =
                crate::commands::copy_builtin_prompt_impl("code-review", &advertised).unwrap();
            assert_eq!(written, advertised.join("code-review.md"));
            service.sync().await;
            assert!(
                service
                    .list()
                    .iter()
                    .any(|prompt| prompt.provider == "local" && prompt.name == "code-review")
            );
            assert!(!second.exists());
            if custom {
                assert!(!default.exists());
            }
        }
    }

    #[test]
    fn the_session_lock_root_resolves_to_the_release_location_in_a_debug_build() {
        // The one user-global path deliberately *inconsistent* with its siblings:
        // every other one is dev-isolated so a debug build never touches the
        // installed app's state, and this one must be the opposite or a dev build
        // and the installed app get separate lock directories and neither ever
        // sees the other's lock. This test runs in a debug build, so if anyone
        // routes it through `config_dir()` for consistency it fails here.
        //
        // Pinned to the expected value rather than merely asserted different from
        // `config_dir()`: inequality would also hold if the root drifted somewhere
        // else entirely, and it would break spuriously if a developer pointed
        // `SWITCHBOARD_CONFIG_DIR` at the release directory.
        let expected = directories::ProjectDirs::from("", "", "switchboard")
            .map(|dirs| dirs.config_dir().to_path_buf());
        assert_eq!(
            session_lock_root(),
            expected,
            "the session lock root must resolve to the release config path in every build profile"
        );
    }

    #[test]
    fn activation_command_errors_serialize_kind_separately_from_message() {
        let error = ActivationCommandError::from(AppError::ProjectNotLoaded(Uuid::nil()));
        let wire = serde_json::to_value(error).expect("activation error serializes");

        assert_eq!(wire["type"], "project_not_loaded");
        assert_eq!(
            wire["message"],
            format!("project {} is not loaded", Uuid::nil())
        );
    }

    #[test]
    fn override_dir_is_used_verbatim() {
        let path = debug_config_dir(Some("/tmp/switchboard-test".into()))
            .expect("an explicit override always yields a path");
        assert_eq!(path, PathBuf::from("/tmp/switchboard-test"));
    }

    #[test]
    fn no_override_falls_back_to_switchboard_dev() {
        // Routes through `ProjectDirs`, which is `None` only on a host with no
        // resolvable home (not a dev machine or normal CI). Skip rather than
        // unwrap so an exotic host degrades quietly instead of panicking.
        if let Some(path) = debug_config_dir(None) {
            assert!(path.ends_with("switchboard-dev"));
        }
    }

    #[test]
    fn secret_store_factories_select_the_build_mode_backends() {
        let _: crate::secret_store::AggregateSecretStore = build_release_secret_store();
        let _: crate::secret_store::FileSecretStore =
            build_debug_secret_store(std::path::Path::new("/tmp/switchboard-test"));
    }

    #[tokio::test]
    async fn open_argv_failure_includes_stderr() {
        let err = run_open_argv(vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "echo missing editor >&2; exit 7".to_owned(),
        ])
        .await
        .unwrap_err();

        assert!(err.contains("`/bin/sh` failed"));
        assert!(err.contains("missing editor"));
    }
}
