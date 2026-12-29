<script lang="ts">
  import { onMount } from "svelte";
  import { ChevronRight, FolderOpen } from "@lucide/svelte";
  import { SETTINGS_SECTIONS, type SettingsSection } from "$lib/settingsSections";
  import { theme, type ThemeMode } from "$lib/theme.svelte";
  import { agentCopy } from "$lib/agentCopy.svelte";
  import type { AgentCopyMode } from "$lib/agentCopyMode";
  import { cn } from "$lib/utils";
  import { ICON_BUTTON_CLASS, ICON_SIZE } from "$lib/components/ui/iconButton";
  import {
    SEGMENTED_CONTAINER_CLASS,
    SEGMENTED_ITEM_CLASS,
    SEGMENTED_ITEM_ACTIVE_CLASS,
    SEGMENTED_ITEM_INACTIVE_CLASS,
  } from "$lib/components/ui/segmentedControl";
  import HarnessStatusList from "$lib/components/HarnessStatusList.svelte";
  import AgentSelectionEditor from "$lib/components/AgentSelectionEditor.svelte";
  import Input from "$lib/components/ui/Input.svelte";
  import Disclosure from "$lib/components/ui/Disclosure.svelte";
  import Switch from "$lib/components/ui/Switch.svelte";
  import CopyButton from "$lib/components/ui/CopyButton.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";
  import { SUPPLEMENTAL_TOOLTIP_DELAY } from "$lib/components/ui/tooltip";
  import { shortcut } from "$lib/platform";
  import {
    loadPreferences,
    preferenceLoadState,
    preferences,
    saveStatus,
    updatePreferences,
  } from "$lib/preferences.svelte";
  import McpServersSettings from "$lib/components/McpServersSettings.svelte";
  import AgentAccessSettings from "$lib/components/AgentAccessSettings.svelte";
  import UpdateSettings from "$lib/components/UpdateSettings.svelte";
  import { UPDATE_COPY } from "$lib/updateCopy";
  import {
    localPromptsDir,
    openLocalPromptsDir,
    workflowsDir as workflowsDirApi,
    openWorkflowsDir,
    notificationAvailability,
  } from "$lib/api";
  import type { AgentSelection, HarnessKind, NotificationAvailability } from "$lib/types";
  import { EFFORT_OPTIONS, modelLabel, selectionIsValid } from "$lib/agentSelection";
  import { HARNESS_LABEL, ALL_HARNESSES } from "$lib/harnessDisplay";
  import { workflowAuthoringPrompt } from "$lib/workflowAuthoring";
  import { promptAuthoringPrompt } from "$lib/promptAuthoring";
  import { ORCHESTRATOR_PROMPTS } from "$lib/orchestratorPrompt";

  let { onClose, section = null }: { onClose: () => void; section?: SettingsSection | null } =
    $props();
  // What macOS will actually do, as opposed to what the toggle below says. Only
  // the suppressed case is surfaced; `unavailable` (a dev build that isn't an
  // installed app) earns its place by *not* rendering that warning, since
  // "macOS is blocking notifications" would be wrong there.
  let notifyAvailability = $state<NotificationAvailability | null>(null);
  let promptsDir = $state<string | null>(null);
  let promptsDirError = $state<string | null>(null);
  let workflowsDir = $state<string | null>(null);
  let workflowsDirError = $state<string | null>(null);
  const activeSection = $derived(section ?? "general");
  let agentDefaultDrafts = $state<Partial<Record<HarnessKind, AgentSelection>>>({});
  // Which agent-defaults cards are open, following the person's clicks. A
  // constant `open` closed a card whenever its header's default changed:
  // Svelte re-applies `open` with the header text.
  let openDefaultCards = $state<Record<HarnessKind, boolean>>({
    claude_code: true,
    codex: false,
    antigravity: false,
  });
  const workflowPrompt = $derived(workflowAuthoringPrompt(workflowsDir));
  const localPromptInstructions = $derived(promptAuthoringPrompt(promptsDir));

  const themeOptions: { mode: ThemeMode; label: string }[] = [
    { mode: "system", label: "System" },
    { mode: "light", label: "Light" },
    { mode: "dark", label: "Dark" },
  ];

  const copyOptions: { mode: AgentCopyMode; label: string }[] = [
    { mode: "last_answer_block", label: "Final Response" },
    { mode: "full_answer", label: "Entire Response" },
  ];

  const terminalOptions = [
    { label: "Terminal", value: "Terminal" },
    { label: "iTerm", value: "iTerm" },
  ] as const;

  // `note` adds a parenthetical clarifier rendered after the action — used where
  // the key isn't literal (the compose-bar number keys map to a chip's position,
  // not a fixed digit).
  const shortcuts: { action: string; keys: string[]; note?: string }[] = [
    { action: "Open command palette", keys: ["⌘", "⇧", "P"] },
    { action: "Focus message box", keys: ["⌘", "K"] },
    { action: "Add project", keys: ["⌘", "N"], note: "Projects view" },
    { action: "Add repository", keys: ["⌘", "N"], note: "Git view" },
    { action: "Add agent", keys: ["⌘", "⇧", "N"], note: "Projects view" },
    { action: "Toggle reading mode", keys: ["⌘", "⇧", "R"], note: "Projects view" },
    { action: "Refresh all repositories", keys: ["⌘", "R"], note: "Git view" },
    { action: "Jump to next unread project", keys: ["⌘", "G"] },
    { action: "Toggle Projects / Git view", keys: ["⌘", "⇧", "G"] },
    { action: "Show current project in Git view", keys: ["⌘", "⇧", "F"] },
    { action: "Open selection in editor", keys: ["⌘", "⇧", "E"] },
    { action: "Expand or restore Git details panel", keys: ["⌘", "⇧", "D"] },
    { action: "Toggle projects sidebar", keys: ["⌘", "B"] },
    { action: "Toggle agents sidebar", keys: ["⌘", "⇧", "B"] },
    { action: "Toggle Agents / Pins sidebar", keys: ["⌘", "⌥", "P"] },
    { action: "Toggle both sidebars", keys: ["⌘", "⌥", "B"] },
    { action: "Toggle settings", keys: ["⌘", ","] },
    { action: "Toggle notifications", keys: ["⌘", "⇧", "M"] },
    {
      action: "Toggle a compose recipient",
      keys: ["⌘", "1–9"],
      note: "by chip position",
    },
    { action: "Select all compose recipients", keys: ["⌘", "⇧", "A"] },
    {
      action: "Send to pane",
      keys: ["⌘", "⌥", "1–9"],
      note: "by pane position, when split; shows the pane if hidden",
    },
    {
      action: "Cycle to previous / next pane",
      keys: ["⌘", "⇧", "[ / ]"],
      note: "by position, when split; shows the pane if hidden",
    },
    {
      action: "Send to clicked pane",
      keys: ["⌘", "Click"],
      note: "anywhere in the pane; hold ⌘ to preview",
    },
    {
      action: "Solo an agent in its pane",
      keys: ["⌥", "Click"],
      note: "on the eye toggle, agents sidebar",
    },
  ];

  /// Whether the last failed preference save involved any of `keys` — so the
  /// warning renders beside the control the user actually touched instead of in
  /// whichever section happens to own the renderer.
  function saveFailedFor(...keys: string[]): boolean {
    return saveStatus.error !== null && keys.some((k) => saveStatus.keys.includes(k));
  }

  const sectionClass = "border-border space-y-3 border-t pt-5";
  const sectionHeadingClass = "text-fg text-base font-semibold";

  onMount(() => {
    void loadPreferences();
    void localPromptsDir()
      .then((path) => {
        promptsDir = path;
        promptsDirError = null;
      })
      .catch((e: unknown) => {
        promptsDir = null;
        promptsDirError = e instanceof Error ? e.message : String(e);
      });
    void workflowsDirApi()
      .then((path) => {
        workflowsDir = path;
        workflowsDirError = null;
      })
      .catch((e: unknown) => {
        workflowsDir = null;
        workflowsDirError = e instanceof Error ? e.message : String(e);
      });
    void notificationAvailability()
      .then((a) => {
        notifyAvailability = a;
      })
      .catch((e: unknown) => {
        // A failed probe is not a failed feature: leave the hint unrendered
        // rather than claiming something is wrong that we couldn't check.
        notifyAvailability = null;
        console.error("[switchboard] notification availability check failed", e);
      });
  });

  function openPromptsDir(): void {
    void openLocalPromptsDir().catch((e: unknown) => {
      console.error("[switchboard] open local prompts folder failed", e);
    });
  }

  function openWorkflowsFolder(): void {
    void openWorkflowsDir().catch((e: unknown) => {
      console.error("[switchboard] open workflows folder failed", e);
    });
  }

  async function updateAgentDefault(
    harness: HarnessKind,
    selection: AgentSelection,
  ): Promise<void> {
    const draft = copySelection(selection);
    agentDefaultDrafts[harness] = draft;
    if (harness === "antigravity" && !selectionIsValid(draft, harness)) return;

    await loadPreferences();
    const agentDefaults = structuredClone($state.snapshot(preferences.agent_defaults));
    agentDefaults[harness] = {
      model_choices: [...draft.model_choices],
      effort_choices: [...draft.effort_choices],
      default_model: draft.model,
      default_effort: draft.effort,
      default_compaction_limit: draft.compaction_limit,
    };
    await updatePreferences({ agent_defaults: agentDefaults });
  }

  function copySelection(selection: AgentSelection): AgentSelection {
    return {
      ...selection,
      model_choices: [...selection.model_choices],
      effort_choices: [...selection.effort_choices],
    };
  }

  function defaultSelection(harness: HarnessKind): AgentSelection {
    const defaults = preferences.agent_defaults[harness];
    return {
      model: defaults.default_model,
      effort: defaults.default_effort,
      model_choices: defaults.model_choices,
      effort_choices: defaults.effort_choices,
      compaction_limit: defaults.default_compaction_limit,
    };
  }

  function defaultModelLabel(harness: HarnessKind): string {
    const model = preferences.agent_defaults[harness].default_model;
    if (model === null) return "Not set";
    return modelLabel(harness, model);
  }

  function defaultEffortLabel(harness: HarnessKind): string {
    const effort = preferences.agent_defaults[harness].default_effort;
    if (effort === null) return "Not set";
    return EFFORT_OPTIONS[harness].find((option) => option.value === effort)?.label ?? effort;
  }

  function editableDefaultSelection(harness: HarnessKind): AgentSelection {
    return agentDefaultDrafts[harness] ?? defaultSelection(harness);
  }
</script>

<div class="flex min-h-0 flex-1 flex-col" data-testid="settings-view">
  <div class="shrink-0 px-8">
    <div class="w-full max-w-2xl">
      <div class="flex h-16 items-center justify-between gap-3">
        <h1 class="text-fg text-2xl font-semibold">
          {SETTINGS_SECTIONS.find((section) => section.id === activeSection)?.label}
        </h1>
        <button
          type="button"
          class={ICON_BUTTON_CLASS}
          aria-label="Close settings"
          data-testid="settings-close"
          onclick={onClose}
        >
          <svg
            width={ICON_SIZE}
            height={ICON_SIZE}
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M18 6 6 18M6 6l12 12" />
          </svg>
        </button>
      </div>
    </div>
  </div>
  <!-- Keep drafts and pending operations alive when changing categories. -->
  <div
    id="settings-panel-general"
    hidden={activeSection !== "general"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-general"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass}>
        <div>
          <h2 class={sectionHeadingClass}>{UPDATE_COPY.settings.heading}</h2>
        </div>
        <UpdateSettings />
      </section>

      <section class={cn(sectionClass, "mt-7")}>
        <div>
          <h2 class={sectionHeadingClass}>Theme</h2>
        </div>

        <div
          class={cn(SEGMENTED_CONTAINER_CLASS, "inline-grid w-56 grid-cols-3")}
          role="radiogroup"
          aria-label="Theme"
        >
          {#each themeOptions as option (option.mode)}
            <button
              type="button"
              role="radio"
              class={cn(
                SEGMENTED_ITEM_CLASS,
                "flex items-center justify-center",
                theme.mode === option.mode
                  ? SEGMENTED_ITEM_ACTIVE_CLASS
                  : SEGMENTED_ITEM_INACTIVE_CLASS,
              )}
              aria-checked={theme.mode === option.mode}
              onclick={() => theme.set(option.mode)}
            >
              {option.label}
            </button>
          {/each}
        </div>
      </section>

      <section class={cn(sectionClass, "mt-7")}>
        <div>
          <h2 class={sectionHeadingClass}>Agent Message Copy Behavior</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Agent responses can include progress notes before tool calls, then a final response
            after the work is done. Choose what the copy button captures.
          </p>
        </div>

        <div
          class={cn(SEGMENTED_CONTAINER_CLASS, "inline-grid w-72 grid-cols-2")}
          role="radiogroup"
          aria-label="Agent message copy"
        >
          {#each copyOptions as option (option.mode)}
            <button
              type="button"
              role="radio"
              class={cn(
                SEGMENTED_ITEM_CLASS,
                "flex items-center justify-center",
                agentCopy.mode === option.mode
                  ? SEGMENTED_ITEM_ACTIVE_CLASS
                  : SEGMENTED_ITEM_INACTIVE_CLASS,
              )}
              aria-checked={agentCopy.mode === option.mode}
              onclick={() => agentCopy.set(option.mode)}
            >
              {option.label}
            </button>
          {/each}
        </div>
      </section>

      <section class={cn(sectionClass, "mt-7")} data-testid="external-app-prefs">
        <div>
          <h2 class={sectionHeadingClass}>External Apps</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Used when opening projects and worktrees, and when resuming an agent interactively.
          </p>
        </div>

        <div class="space-y-1.5">
          <label for="external-editor-command" class="text-muted block text-xs"
            >Editor command</label
          >
          <Input
            id="external-editor-command"
            data-testid="external-editor-command"
            placeholder="code"
            value={preferences.editor_command ?? ""}
            disabled={!preferenceLoadState.ready}
            onchange={(e: Event) => {
              const v = (e.currentTarget as HTMLInputElement).value.trim();
              void updatePreferences({ editor_command: v === "" ? null : v });
            }}
          />
        </div>

        <div class="space-y-1.5">
          <span id="external-terminal-app-label" class="text-muted block text-xs">Terminal app</span
          >
          <div
            class={cn(SEGMENTED_CONTAINER_CLASS, "inline-grid w-56 grid-cols-2")}
            role="radiogroup"
            aria-labelledby="external-terminal-app-label"
            aria-disabled={!preferenceLoadState.ready}
            data-testid="external-terminal-app"
            data-value={preferences.terminal_app}
          >
            {#each terminalOptions as option (option.value)}
              <button
                type="button"
                role="radio"
                class={cn(
                  SEGMENTED_ITEM_CLASS,
                  "flex items-center justify-center",
                  preferences.terminal_app === option.value
                    ? SEGMENTED_ITEM_ACTIVE_CLASS
                    : SEGMENTED_ITEM_INACTIVE_CLASS,
                )}
                aria-checked={preferences.terminal_app === option.value}
                disabled={!preferenceLoadState.ready}
                data-testid={`external-terminal-app-option-${option.value.toLowerCase()}`}
                onclick={() => void updatePreferences({ terminal_app: option.value })}
              >
                {option.label}
              </button>
            {/each}
          </div>
        </div>

        {#if saveFailedFor("editor_command", "terminal_app")}
          <p
            class="text-status-failed text-xs leading-relaxed"
            data-testid="external-apps-save-error"
          >
            Couldn't save your external app preferences ({saveStatus.error}). The change applies for
            now but may not survive a restart.
          </p>
        {/if}
      </section>
    </div>
  </div>
  <div
    id="settings-panel-agents"
    hidden={activeSection !== "agents"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-agents"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass}>
        <div>
          <h2 class={sectionHeadingClass}>Supported CLIs</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            The AI coding CLIs Switchboard runs. Install and sign in to the ones you want to use.
          </p>
        </div>
        <HarnessStatusList />
      </section>

      <section class={cn(sectionClass, "mt-7")} data-testid="agent-defaults-settings">
        <div>
          <h2 class={sectionHeadingClass}>Agent Defaults</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Choose which models and reasoning efforts are available for quick switching from the
            Agents sidebar, and which ones new agents start with. New projects use the same defaults
            for their initial agents.
          </p>
        </div>

        {#if preferenceLoadState.ready}
          <div class="space-y-2">
            {#each ALL_HARNESSES as harness (harness)}
              <details
                class="group/defaults border-border bg-raised rounded-md border"
                bind:open={openDefaultCards[harness]}
              >
                <summary
                  class="bg-panel text-fg hover:bg-control-hover focus-visible:ring-focus flex min-h-11 cursor-pointer list-none items-center gap-3 rounded-md px-3 py-2.5 text-sm font-medium outline-none group-open/defaults:rounded-b-none focus-visible:ring-1 focus-visible:ring-inset [&::-webkit-details-marker]:hidden"
                  data-testid={`agent-defaults-${harness}-summary`}
                >
                  <span class="shrink-0">{HARNESS_LABEL[harness]}</span>
                  <span
                    class="text-muted min-w-0 flex-1 text-right text-xs font-normal [overflow-wrap:anywhere]"
                  >
                    <span class="sr-only">Default model:&nbsp;</span>{defaultModelLabel(
                      harness,
                    )}<span aria-hidden="true">&nbsp;·&nbsp;</span><span class="sr-only"
                      >Default effort:&nbsp;</span
                    >{defaultEffortLabel(harness)}
                  </span>
                  <ChevronRight
                    size={16}
                    strokeWidth={1.8}
                    aria-hidden="true"
                    class="text-muted shrink-0 transition-transform group-open/defaults:rotate-90"
                  />
                </summary>
                <div class="border-border border-t p-3">
                  <AgentSelectionEditor
                    {harness}
                    selection={editableDefaultSelection(harness)}
                    context="default"
                    onChange={(selection) => updateAgentDefault(harness, selection)}
                    testidPrefix={`settings-selection-${harness}`}
                  />
                </div>
              </details>
            {/each}
          </div>
        {:else}
          <div
            class="border-border bg-raised text-muted rounded-md border px-3 py-3 text-sm"
            data-testid="agent-defaults-loading"
          >
            Loading agent defaults…
          </div>
        {/if}

        {#if saveFailedFor("agent_defaults")}
          <p class="text-status-failed text-xs" data-testid="agent-defaults-save-error">
            Couldn't save agent defaults. Your changes still apply for this session.
          </p>
        {/if}
      </section>

      <section class={cn(sectionClass, "mt-7")} data-testid="browser-access-prefs">
        <div>
          <h2 class={sectionHeadingClass}>Browser access</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Claude agents can work in Chrome — opening pages, reading console errors, filling forms,
            checking a page you just changed. Requires the Claude in Chrome extension. Agents share
            your existing logins, so they reach anything you're already signed in to.
          </p>
        </div>

        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class="text-fg text-sm">Let Claude agents use Chrome</div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              Agents act in your browser without asking first, the same way they run other tools in
              Switchboard. Which sites they may act on is controlled in the Chrome extension's own
              settings.
            </p>
            <p class="text-muted mt-1 text-xs leading-relaxed">
              Changes take effect on each agent's next turn. A turn already running keeps browser
              access until it finishes — cancel it to stop sooner.
            </p>
          </div>
          <Switch
            checked={preferences.claude_chrome_enabled}
            disabled={!preferenceLoadState.ready}
            ariaLabel="Let Claude agents use Chrome"
            testid="claude-chrome-toggle"
            onclick={() =>
              void updatePreferences({ claude_chrome_enabled: !preferences.claude_chrome_enabled })}
          />
        </div>

        <Disclosure id="browser-access-help" label="Chrome setup and usage details">
          <p>
            This needs the <span class="text-fg">Claude in Chrome</span> extension installed, and a Claude
            Pro, Max, Team, or Enterprise plan. Switchboard can't tell whether the extension is there
            — if it isn't, agents run normally and simply report that the browser is unavailable when
            they try to use it.
          </p>
          <p>
            Codex's browser access is separate and is configured in the ChatGPT desktop app. This
            setting doesn't affect it.
          </p>
          <p>
            Browser tools are loaded on every Claude turn while this is on, which uses a little
            context whether or not the agent reaches for them.
          </p>
          <p>
            If more than one browser is connected to your Claude account, the first agent that needs
            the browser will ask which one to use. Answer it once and the choice is remembered.
          </p>
        </Disclosure>

        {#if saveFailedFor("claude_chrome_enabled")}
          <p
            class="text-status-failed text-xs leading-relaxed"
            data-testid="claude-chrome-save-error"
          >
            Couldn't save your preferences ({saveStatus.error}). The change applies for now but may
            not survive a restart.
          </p>
        {/if}
      </section>
    </div>
  </div>
  <div
    id="settings-panel-notifications"
    hidden={activeSection !== "notifications"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-notifications"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass} data-testid="notification-prefs">
        <div>
          <h2 class={sectionHeadingClass}>Notifications</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Get a macOS notification when a project's agents and queued work finish, or a workflow
            ends.
          </p>
        </div>

        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class="text-fg text-sm">Notify me when agents finish</div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              Turn this off to stop all notifications, including sound.
            </p>
          </div>
          <Switch
            checked={preferences.notify_on_completion}
            disabled={!preferenceLoadState.ready}
            ariaLabel="Notify me when agents finish"
            testid="notify-toggle"
            onclick={() =>
              void updatePreferences({ notify_on_completion: !preferences.notify_on_completion })}
          />
        </div>

        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class={cn("text-sm", preferences.notify_on_completion ? "text-fg" : "text-muted")}>
              Also notify me about other projects while I'm using Switchboard
            </div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              The projects sidebar shows a checkmark when a project finishes in the background. Turn
              this on to get a notification too.
            </p>
            <p class="text-muted mt-1 text-xs leading-relaxed">
              Also applies to the project on screen when reading mode is on.
            </p>
          </div>
          <Switch
            checked={preferences.notify_while_focused}
            disabled={!preferenceLoadState.ready || !preferences.notify_on_completion}
            ariaLabel="Also notify me about other projects while I'm using Switchboard"
            testid="notify-while-focused-toggle"
            onclick={() =>
              void updatePreferences({ notify_while_focused: !preferences.notify_while_focused })}
          />
        </div>

        <Disclosure id="notification-help" label="How notifications work">
          <p>
            Switchboard can post a macOS notification when your agents finish — after every
            recipient has responded and any work queued behind it has also finished, and when a
            workflow run reaches its end.
          </p>
          <p>
            While you're using Switchboard, notifications require “Also notify me about other
            projects while I'm using Switchboard” to be on. The project on screen only notifies when
            reading mode is on.
          </p>
          <p>
            Whether a notification appears as a banner, plays a sound, or both is set in System
            Settings → Notifications → Applications → Switchboard.
          </p>
          <p>
            Press {shortcut("mod", "shift", "M")} to toggle notifications from anywhere. While they're
            off, a crossed-out bell in the header turns them back on.
          </p>
        </Disclosure>

        {#if saveFailedFor("notify_on_completion", "notify_while_focused")}
          <p class="text-status-failed text-xs leading-relaxed" data-testid="notify-save-error">
            Couldn't save your preferences ({saveStatus.error}). The change applies for now but may
            not survive a restart.
          </p>
        {/if}

        {#if notifyAvailability === "suppressed"}
          <p class="text-status-failed text-xs leading-relaxed" data-testid="notify-suppressed">
            macOS is blocking notifications for Switchboard, so this setting has no effect. Turn
            them back on in System Settings → Notifications → Applications → Switchboard.
          </p>
        {/if}
      </section>
      <section class={cn(sectionClass, "mt-7")} data-testid="reading-mode-prefs">
        <h2 class={sectionHeadingClass}>Reading mode</h2>
        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class="text-fg text-sm">Turn on reading mode automatically when I send</div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              Hide the compose box after sending a message or starting a workflow, until the project
              finishes.
            </p>
          </div>
          <Switch
            checked={preferences.auto_reading_mode}
            disabled={!preferenceLoadState.ready}
            ariaLabel="Turn on reading mode automatically when I send"
            testid="auto-reading-mode-toggle"
            onclick={() =>
              void updatePreferences({ auto_reading_mode: !preferences.auto_reading_mode })}
          />
        </div>

        <Disclosure id="reading-mode-help" label="How reading mode works">
          <p>
            Every message you send — and every workflow you start — puts that project into
            <span class="text-fg">reading mode</span>, exactly as if you'd pressed the reading-mode
            button yourself: the compose box hides until the project finishes, and the project's
            completion notifies you like any other project's. Reading mode turns itself off when the
            project goes quiet.
          </p>
          <p>
            To send a follow-up while agents are still working, leave reading mode first — click the
            highlighted reading-mode button in the pane header, or press ⌘⇧R. And while you're
            working in Switchboard, the completion alert only arrives if “Also notify me about other
            projects while I'm using Switchboard” is on in Notifications.
          </p>
        </Disclosure>

        {#if saveFailedFor("auto_reading_mode")}
          <p
            class="text-status-failed text-xs leading-relaxed"
            data-testid="reading-mode-save-error"
          >
            Couldn't save your preferences ({saveStatus.error}). The change applies for now but may
            not survive a restart.
          </p>
        {/if}
      </section>
    </div>
  </div>
  <div
    id="settings-panel-prompts"
    hidden={activeSection !== "prompts"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-prompts"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass}>
        <div>
          <h2 class={sectionHeadingClass}>Built-in prompts</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Switchboard includes read-only example prompts. To customize one, choose “Copy to my
            prompts” in the picker, then edit your copy.
          </p>
        </div>
        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class="text-fg text-sm">Show built-in prompts</div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              Turn this off to hide examples from the prompt picker.
            </p>
          </div>
          <Switch
            checked={preferences.show_builtin_prompts}
            disabled={!preferenceLoadState.ready}
            ariaLabel="Show built-in prompts"
            testid="show-builtins-toggle"
            onclick={() =>
              void updatePreferences({ show_builtin_prompts: !preferences.show_builtin_prompts })}
          />
        </div>
      </section>

      <section class={cn(sectionClass, "mt-7")}>
        <div>
          <h2 class={sectionHeadingClass}>Local prompts</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Your prompt files are available in every project on this Mac.
          </p>
        </div>

        <div
          class="border-border bg-panel flex min-h-12 items-center gap-2 rounded-md border px-2.5 py-2"
        >
          <div class="min-w-0 flex-1">
            <div class="text-muted text-xs leading-4">Local prompts folder</div>
            {#if promptsDir}
              <Tooltip
                label={promptsDir}
                delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
                focusable={false}
              >
                {#snippet trigger(props)}
                  <div
                    {...props}
                    class="text-fg truncate font-mono text-[11px] leading-4"
                    data-testid="local-prompts-dir"
                  >
                    {promptsDir}
                  </div>
                {/snippet}
              </Tooltip>
            {:else if promptsDirError}
              <Tooltip
                label={promptsDirError}
                delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
                focusable={false}
              >
                {#snippet trigger(props)}
                  <div {...props} class="text-status-failed truncate text-xs leading-4">
                    {promptsDirError}
                  </div>
                {/snippet}
              </Tooltip>
            {:else}
              <div class="text-muted truncate text-xs leading-4">Loading…</div>
            {/if}
          </div>
          <Tooltip label="Open local prompts folder in Finder" side="top">
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class={cn(ICON_BUTTON_CLASS, "shrink-0")}
                aria-label="Open local prompts folder in Finder"
                data-testid="local-prompts-open"
                disabled={promptsDir === null}
                onclick={openPromptsDir}
              >
                <FolderOpen size={14} strokeWidth={1.8} aria-hidden="true" />
              </button>
            {/snippet}
          </Tooltip>
        </div>
        <Disclosure id="local-prompt-help" label="How to create local prompts">
          <p>
            Create a Markdown file in the folder above, then choose “Sync prompts” in the compose
            bar's prompt picker.
          </p>
          <div class="flex items-start gap-2 py-2.5">
            <div class="min-w-0 flex-1">
              <h3 class="text-fg text-sm font-medium">Create with an AI agent</h3>
              <p>Copy these instructions into a coding agent to create a prompt for your task.</p>
            </div>
            <Tooltip label="Copy Prompt" side="top">
              {#snippet trigger(props)}
                <span {...props} class="shrink-0">
                  <CopyButton
                    text={localPromptInstructions}
                    label="Copy local prompt authoring instructions"
                    testid="local-prompt-authoring-copy"
                  />
                </span>
              {/snippet}
            </Tooltip>
          </div>
          <pre
            data-testid="local-prompt-authoring-prompt"
            class="bg-raised text-fg max-h-80 overflow-auto rounded-md px-3 py-2.5 font-mono text-[11px] leading-relaxed break-words whitespace-pre-wrap">{localPromptInstructions}</pre>
        </Disclosure>
      </section>

      <section class={cn(sectionClass, "mt-7")} data-testid="prompt-settings-section">
        <div>
          <h2 class={sectionHeadingClass}>Prompt servers (MCP)</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Add MCP servers that expose prompts (e.g. Tiddly). Their prompts become available to
            every agent via the compose bar. Bearer tokens are stored in your OS keychain, never in
            config.
          </p>
        </div>

        <McpServersSettings />
      </section>
    </div>
  </div>
  <div
    id="settings-panel-workflows"
    hidden={activeSection !== "workflows"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-workflows"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass}>
        <div>
          <h2 class={sectionHeadingClass}>Built-in workflows</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Switchboard includes read-only example workflows. To customize one, choose “Copy to my
            workflows” in the picker, then edit your copy.
          </p>
        </div>
        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0">
            <div class="text-fg text-sm">Show built-in workflows</div>
            <p class="text-muted mt-0.5 text-xs leading-relaxed">
              Turn this off to hide examples from the workflow picker.
            </p>
          </div>
          <Switch
            checked={preferences.show_builtin_workflows}
            disabled={!preferenceLoadState.ready}
            ariaLabel="Show built-in workflows"
            testid="workflows-show-builtins-toggle"
            onclick={() =>
              void updatePreferences({
                show_builtin_workflows: !preferences.show_builtin_workflows,
              })}
          />
        </div>
      </section>
      <section class={cn(sectionClass, "mt-7")}>
        <div>
          <h2 class={sectionHeadingClass}>Workflows</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Your workflows are available in every project on this Mac.
          </p>
        </div>
        <div
          class="border-border bg-panel flex min-h-12 items-center gap-2 rounded-md border px-2.5 py-2"
        >
          <div class="min-w-0 flex-1">
            <div class="text-muted text-xs leading-4">Workflows folder</div>
            {#if workflowsDir}
              <Tooltip
                label={workflowsDir}
                delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
                focusable={false}
              >
                {#snippet trigger(props)}
                  <div
                    {...props}
                    class="text-fg truncate font-mono text-[11px] leading-4"
                    data-testid="workflows-dir"
                  >
                    {workflowsDir}
                  </div>
                {/snippet}
              </Tooltip>
            {:else if workflowsDirError}
              <Tooltip
                label={workflowsDirError}
                delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
                focusable={false}
              >
                {#snippet trigger(props)}
                  <div {...props} class="text-status-failed truncate text-xs leading-4">
                    {workflowsDirError}
                  </div>
                {/snippet}
              </Tooltip>
            {:else}
              <div class="text-muted truncate text-xs leading-4">Loading…</div>
            {/if}
          </div>
          <Tooltip label="Open workflows folder in Finder" side="top">
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class={cn(ICON_BUTTON_CLASS, "shrink-0")}
                aria-label="Open workflows folder in Finder"
                data-testid="workflows-open"
                disabled={workflowsDir === null}
                onclick={openWorkflowsFolder}
              >
                <FolderOpen size={14} strokeWidth={1.8} aria-hidden="true" />
              </button>
            {/snippet}
          </Tooltip>
        </div>

        <Disclosure id="workflow-help" label="How to create and run workflows">
          <p>
            Add YAML files to the folder above, or use “Copy to my workflows” on a built-in. Run
            them from the compose bar's <span class="font-medium">Workflow</span> button.
          </p>
          <div class="overflow-hidden" data-testid="workflow-authoring">
            <div class="flex items-start gap-2 py-2.5">
              <div class="min-w-0 flex-1">
                <h3 class="text-fg text-sm font-medium">Create with an AI agent</h3>
                <p>Copy this prompt into a coding agent to create a custom workflow.</p>
              </div>
              <Tooltip label="Copy Prompt" side="top">
                {#snippet trigger(props)}
                  <span {...props} class="shrink-0">
                    <CopyButton
                      text={workflowPrompt}
                      label="Copy workflow authoring prompt"
                      testid="workflow-authoring-copy"
                    />
                  </span>
                {/snippet}
              </Tooltip>
            </div>

            <pre
              id="workflow-authoring-prompt"
              data-testid="workflow-authoring-prompt"
              class="bg-raised text-fg max-h-80 overflow-auto rounded-md px-3 py-2.5 font-mono text-[11px] leading-relaxed break-words whitespace-pre-wrap">{workflowPrompt}</pre>
          </div>
        </Disclosure>
      </section>
    </div>
  </div>
  <div
    id="settings-panel-agent-access"
    hidden={activeSection !== "agent-access"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-agent-access"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass} data-testid="agent-access-settings">
        <div>
          <h2 class={sectionHeadingClass}>Switchboard's MCP server</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            Let an AI agent you run elsewhere (Claude Code, Codex, or Claude Desktop) work
            Switchboard over MCP the way you do from the keyboard: create projects and agents, send
            messages and wait for the replies, forward one agent's output to others, and run
            workflows. Its messages appear here like yours, and you can stop them the same way.
          </p>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            An agent connected over MCP has the same reach as the keyboard. Agents run without
            approval prompts, so any program holding the token can run commands on your Mac. It's
            off by default; regenerate the token to cut every client off.
          </p>
        </div>
        <AgentAccessSettings />
      </section>
      <section class={cn(sectionClass, "mt-7")} data-testid="orchestrator-prompt-settings">
        <div>
          <h2 class={sectionHeadingClass}>Orchestrator prompts</h2>
          <p class="text-muted mt-1 text-sm leading-relaxed">
            The tools tell a connected agent how Switchboard works, not how to think. These prompts
            make it your stand-in: it decides and directs, questions the way you would, and never
            writes code itself. They share every rule and differ in the lens: an engineering
            manager's, or a data scientist's. Give one to your orchestration agent, and edit the
            rules to match yours.
          </p>
        </div>
        {#each ORCHESTRATOR_PROMPTS as prompt (prompt.id)}
          <Disclosure
            id={`${prompt.id}-help`}
            label={`Read and copy the ${prompt.title} orchestrator prompt`}
          >
            <div class="overflow-hidden" data-testid={`${prompt.id}-authoring`}>
              <div class="flex items-start gap-2 py-2.5">
                <div class="min-w-0 flex-1">
                  <h3 class="text-fg text-sm font-medium">Give the orchestrating agent its role</h3>
                  <p>
                    {prompt.description} Copy the whole prompt into the agent that connects over MCP.
                  </p>
                </div>
                <Tooltip label="Copy Prompt" side="top">
                  {#snippet trigger(props)}
                    <span {...props} class="shrink-0">
                      <CopyButton
                        text={prompt.text}
                        label={`Copy ${prompt.title} orchestrator prompt`}
                        testid={`${prompt.id}-copy`}
                      />
                    </span>
                  {/snippet}
                </Tooltip>
              </div>

              <pre
                id={prompt.id}
                data-testid={prompt.id}
                class="bg-raised text-fg max-h-80 overflow-auto rounded-md px-3 py-2.5 font-mono text-[11px] leading-relaxed break-words whitespace-pre-wrap">{prompt.text}</pre>
            </div>
          </Disclosure>
        {/each}
      </section>
    </div>
  </div>
  <div
    id="settings-panel-shortcuts"
    hidden={activeSection !== "shortcuts"}
    class="min-h-0 flex-1 overflow-y-auto px-8 pb-7"
    data-testid="settings-panel-shortcuts"
  >
    <div class="w-full max-w-2xl">
      <section class={sectionClass}>
        <h2 class={sectionHeadingClass}>Shortcuts</h2>

        <div>
          {#each shortcuts as entry (entry.action)}
            <div class="flex min-h-11 items-center justify-between gap-4 py-2">
              <div class="text-fg text-sm" data-testid="shortcut-action">
                {entry.action}{#if entry.note}<span class="text-muted ml-1 text-xs"
                    >({entry.note})</span
                  >{/if}
              </div>
              <div class="flex items-center gap-1">
                {#each entry.keys as key, index (`${entry.action}-${index}`)}
                  <kbd
                    class="border-border bg-raised text-muted flex h-6 min-w-6 items-center justify-center rounded border px-1.5 font-mono text-[11px] font-medium"
                  >
                    {key}
                  </kbd>
                {/each}
              </div>
            </div>
          {/each}
        </div>
      </section>
    </div>
  </div>
</div>
