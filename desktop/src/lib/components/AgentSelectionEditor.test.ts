import { describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import type { AgentSelection, HarnessKind } from "$lib/types";
import AgentSelectionEditor from "./AgentSelectionEditor.svelte";

// No model agy offers today lacks an effort axis, but the pickers still handle
// one (agy 1.1.19 offered two), so these tests add one to the model table.
vi.mock("$lib/antigravityModels.json", async (importOriginal) =>
  (await import("../../../tests/fixtures/antigravityModels")).withStandIns(importOriginal),
);

const BASE: AgentSelection = {
  model: "opus",
  effort: "high",
  model_choices: ["opus", "sonnet"],
  effort_choices: ["high", "medium"],
  compaction_limit: "1m",
};

describe("AgentSelectionEditor", () => {
  it("disables unsupported Codex efforts without dropping saved quick choices", () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "codex",
        selection: {
          model: "gpt-6-luna",
          effort: "ultra",
          model_choices: ["gpt-6-luna", "gpt-6.2-sol"],
          effort_choices: ["max", "ultra"],
          compaction_limit: "auto",
        },
        context: "start",
        onChange,
      },
    });

    expect(screen.getByTestId("agent-selection-effort-choice-ultra")).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    const assignment = screen.getByTestId("agent-selection-effort-current");
    expect(within(assignment).getByRole("option", { name: "Ultra" })).toBeDisabled();
    expect(within(assignment).getByRole("option", { name: "Max" })).toBeEnabled();
    expect(onChange).not.toHaveBeenCalled();
  });

  it("explains quick choices in dialogs and calls the starting assignment Default", () => {
    render(AgentSelectionEditor, {
      props: { harness: "claude_code", selection: BASE, context: "start", onChange: vi.fn() },
    });

    expect(screen.getByText("Model")).toBeInTheDocument();
    expect(screen.getByText("Reasoning Effort")).toBeInTheDocument();
    expect(screen.getByText(/available for quick switching from the Agents sidebar/)).toBeVisible();
    expect(screen.getAllByText("Default")).toHaveLength(2);
    expect(screen.queryByText(/Quick Choices/)).toBeNull();
  });

  it("removes the current choice when another choice can take over", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: { harness: "claude_code", selection: BASE, context: "current", onChange },
    });

    const opus = screen.getByTestId("agent-selection-model-choice-opus");
    expect(opus).toHaveAttribute("aria-pressed", "true");
    expect(opus).toHaveAttribute("aria-disabled", "false");
    await fireEvent.click(opus);
    expect(onChange).toHaveBeenCalledWith({
      ...BASE,
      model: "sonnet",
      model_choices: ["sonnet"],
    });
  });

  it("locks only the last selected choice on an axis", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: { ...BASE, model_choices: ["opus"] },
        context: "default",
        onChange,
      },
    });

    const opus = screen.getByTestId("agent-selection-model-choice-opus");
    expect(opus).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(opus);
    expect(screen.getByRole("status")).toHaveTextContent(
      "At least one quick choice is required once this axis is configured.",
    );
    expect(onChange).not.toHaveBeenCalled();
  });

  it("omits a redundant default for one choice and shows a selector for two", async () => {
    const onChange = vi.fn();
    const { rerender } = render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: { ...BASE, model_choices: ["opus"] },
        context: "default",
        onChange,
      },
    });

    expect(screen.queryByTestId("agent-selection-model-implicit")).toBeNull();
    expect(screen.queryByTestId("agent-selection-model-current")).toBeNull();

    await rerender({
      harness: "claude_code",
      selection: BASE,
      context: "default",
      onChange,
    });
    expect(screen.getByTestId("agent-selection-model-current")).toBeEnabled();
  });

  it("orders assignment options like the quick-choice toggles", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: {
          ...BASE,
          model: "fable",
          model_choices: ["haiku", "opus", "fable"],
        },
        context: "default",
        onChange: vi.fn(),
      },
    });

    const select = screen.getByTestId("agent-selection-model-current") as HTMLSelectElement;
    expect(Array.from(select.options, (option) => option.value)).toEqual([
      "fable",
      "opus",
      "haiku",
    ]);
  });

  it("promotes the first visible remaining choice when removing the assignment", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: {
          ...BASE,
          model: "haiku",
          model_choices: ["haiku", "opus", "fable"],
        },
        context: "default",
        onChange,
      },
    });

    await fireEvent.click(screen.getByTestId("agent-selection-model-choice-haiku"));
    expect(onChange).toHaveBeenCalledWith({
      ...BASE,
      model: "fable",
      model_choices: ["opus", "fable"],
    });
  });

  it("makes the first choice on an empty existing-agent axis current", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: {
          model: null,
          effort: null,
          model_choices: [],
          effort_choices: [],
          compaction_limit: "1m",
        },
        context: "current",
        onChange,
      },
    });

    await fireEvent.click(screen.getByTestId("agent-selection-model-choice-haiku"));
    expect(onChange).toHaveBeenCalledWith({
      model: "haiku",
      effort: null,
      model_choices: ["haiku"],
      effort_choices: [],
      compaction_limit: "1m",
    });
  });

  it("leaves current assignment out of the existing-agent editor", () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: { ...BASE, model: null, model_choices: ["sonnet"] },
        context: "current",
        onChange,
      },
    });

    expect(screen.queryByTestId("agent-selection-model-current")).toBeNull();
    expect(screen.queryByTestId("agent-selection-model-implicit")).toBeNull();
    expect(onChange).not.toHaveBeenCalled();
  });

  it("preserves unknown choices and allows incompatible effort membership", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: "medium-only-model",
          effort: "medium",
          model_choices: ["retired-model", "medium-only-model"],
          effort_choices: ["medium", "high"],
          compaction_limit: null,
        },
        context: "current",
        onChange,
      },
    });

    expect(screen.getByTestId("agent-selection-model-choice-retired-model")).toBeInTheDocument();
    const high = screen.getByTestId("agent-selection-effort-choice-high");
    expect(high).toBeEnabled();
    await fireEvent.click(high);
    expect(onChange).toHaveBeenCalledWith({
      model: "medium-only-model",
      effort: "medium",
      model_choices: ["retired-model", "medium-only-model"],
      effort_choices: ["medium"],
      compaction_limit: null,
    });
  });

  it("can configure an effort before switching to a model that requires it", async () => {
    let current: AgentSelection = {
      model: "other-three-level-model",
      effort: "high",
      model_choices: ["other-three-level-model"],
      effort_choices: ["high"],
      compaction_limit: null,
    };
    const onChange = vi.fn((next: AgentSelection) => {
      current = next;
    });
    const view = render(AgentSelectionEditor, {
      props: { harness: "antigravity", selection: current, context: "current", onChange },
    });

    await fireEvent.click(screen.getByTestId("agent-selection-effort-choice-medium"));
    expect(current.effort_choices).toEqual(["high", "medium"]);
    await view.rerender({
      harness: "antigravity",
      selection: current,
      context: "current",
      onChange,
    });
    await fireEvent.click(screen.getByTestId("agent-selection-model-choice-medium-only-model"));
    expect(current.model_choices).toEqual(["other-three-level-model", "medium-only-model"]);
    await view.rerender({
      harness: "antigravity",
      selection: current,
      context: "current",
      onChange,
    });
    await fireEvent.click(
      screen.getByTestId("agent-selection-model-choice-other-three-level-model"),
    );
    expect(current).toMatchObject({ model: "medium-only-model", effort: "medium" });
  });

  it("keeps effort membership available while a current model has no effort axis", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: "no-effort-model",
          effort: null,
          model_choices: ["no-effort-model", "three-level-model"],
          effort_choices: ["high", "medium"],
          compaction_limit: null,
        },
        context: "current",
        onChange,
      },
    });

    expect(screen.getByTestId("agent-selection-effort-unavailable")).toHaveTextContent(
      "current model does not use reasoning effort",
    );
    expect(screen.queryByTestId("agent-selection-effort-current")).toBeNull();
    expect(screen.getByTestId("agent-selection-effort-choice-medium")).toBeEnabled();
  });

  it("asks for a model before assigning effort when no model is selected", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: null,
          effort: null,
          model_choices: [],
          effort_choices: ["high"],
          compaction_limit: null,
        },
        context: "current",
        onChange: vi.fn(),
      },
    });

    expect(screen.getByTestId("agent-selection-effort-unavailable")).toHaveTextContent(
      "Choose a model before assigning the reasoning effort.",
    );
  });

  it("explains an incompatible model choice within an assignment editor", async () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: "three-level-model",
          effort: "high",
          model_choices: ["three-level-model", "medium-only-model"],
          effort_choices: ["high"],
          compaction_limit: null,
        },
        context: "default",
        onChange: vi.fn(),
      },
    });

    await fireEvent.change(screen.getByTestId("agent-selection-model-current"), {
      target: { value: "medium-only-model" },
    });
    expect(
      within(screen.getByTestId("agent-selection-model")).getByRole("status"),
    ).toHaveTextContent(
      "No configured reasoning effort is compatible with that model. Add a compatible reasoning effort quick choice, then try again.",
    );
  });

  it("keeps the independent effort default editable for a no-effort default model", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: "no-effort-model",
          effort: "high",
          model_choices: ["no-effort-model", "three-level-model"],
          effort_choices: ["high", "medium"],
          compaction_limit: null,
        },
        context: "default",
        onChange,
      },
    });

    const selector = screen.getByTestId("agent-selection-effort-current");
    expect(within(selector).getByRole("option", { name: "Medium" })).toBeEnabled();
    await fireEvent.change(selector, { target: { value: "medium" } });
    expect(onChange).toHaveBeenCalledWith(expect.objectContaining({ effort: "medium" }));
  });

  it("preserves the independent effort default when choosing a no-effort default model", async () => {
    const onChange = vi.fn();
    render(AgentSelectionEditor, {
      props: {
        harness: "antigravity",
        selection: {
          model: "three-level-model",
          effort: "high",
          model_choices: ["three-level-model", "no-effort-model"],
          effort_choices: ["high", "medium"],
          compaction_limit: null,
        },
        context: "default",
        onChange,
      },
    });

    await fireEvent.change(screen.getByTestId("agent-selection-model-current"), {
      target: { value: "no-effort-model" },
    });
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ model: "no-effort-model", effort: "high" }),
    );
  });

  it("clears interaction feedback when the controlled selection changes externally", async () => {
    const onChange = vi.fn();
    const view = render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: { ...BASE, model_choices: ["opus"] },
        context: "current",
        onChange,
      },
    });
    await fireEvent.click(screen.getByTestId("agent-selection-model-choice-opus"));
    expect(within(screen.getByTestId("agent-selection-model")).getByRole("status")).toBeVisible();

    await view.rerender({
      harness: "claude_code",
      selection: {
        model: "sonnet",
        effort: "high",
        model_choices: ["opus", "sonnet"],
        effort_choices: ["high", "medium"],
        compaction_limit: "1m",
      },
      context: "current",
      onChange,
    });
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
  });
});

describe("the compaction limit field", () => {
  const SONNET: AgentSelection = { ...BASE, model: "sonnet" };

  function limitSelect(): HTMLSelectElement {
    return screen.getByTestId("agent-selection-compaction-limit");
  }

  function optionTexts(): (string | null)[] {
    return Array.from(limitSelect().options, (option) => option.textContent);
  }

  function option(name: string): HTMLElement {
    return within(limitSelect()).getByRole("option", { name });
  }

  it.each(["start", "current", "default"] as const)(
    "is offered for Claude Code and Codex and not for Antigravity (%s)",
    async (context) => {
      const props = { selection: SONNET, context, onChange: vi.fn() };
      const { rerender } = render(AgentSelectionEditor, {
        props: { ...props, harness: "claude_code" },
      });
      expect(screen.getByLabelText("Compaction limit")).toBe(limitSelect());
      expect(limitSelect()).toHaveAccessibleDescription(
        "When the conversation nears this size, Claude Code replaces its older messages with a summary. A higher limit uses more of your plan. Auto is Claude Code's own limit.",
      );

      await rerender({
        ...props,
        harness: "codex",
        selection: { ...SONNET, model: "gpt-6.2-sol", compaction_limit: "auto" },
      });
      expect(limitSelect()).toHaveAccessibleDescription(
        "When the conversation nears this size, Codex replaces its older messages with a summary. A higher limit uses more of your plan. Auto is Codex's own limit.",
      );

      await rerender({
        ...props,
        harness: "antigravity",
        selection: { ...SONNET, model: "gemini-4-neon", compaction_limit: null },
      });
      expect(screen.queryByText("Compaction limit")).toBeNull();
    },
  );

  it.each<[HarnessKind, string | null, string[]]>([
    ["claude_code", "sonnet", ["Auto (400K)", "300K", "400K", "500K", "1M"]],
    ["claude_code", "claude-sonnet-4-6", ["Auto (200K)"]],
    ["claude_code", "claude-unlisted", ["Auto", "300K", "400K", "500K", "1M"]],
    ["claude_code", null, ["Auto", "300K", "400K", "500K", "1M"]],
    ["codex", "gpt-6.2-sol", ["Auto (475K)", "475K", "828K"]],
    ["codex", "gpt-6.3-astra", ["Auto (258K)", "475K", "828K"]],
  ])("offers what fits for %s on %s", (harness, model, expected) => {
    render(AgentSelectionEditor, {
      props: {
        harness,
        selection: { ...BASE, model, compaction_limit: "auto" },
        context: "start",
        onChange: vi.fn(),
      },
    });
    expect(optionTexts()).toEqual(expected);
    expect(limitSelect()).toHaveValue("auto");
  });

  it("greys out a limit the conversation has reached and names the lowest one left", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: SONNET,
        context: "current",
        currentSize: 320_000,
        openingLimit: "1m",
        onChange: vi.fn(),
      },
    });
    expect(option("300K · Would compact now")).toBeDisabled();
    for (const name of ["Auto (400K)", "400K", "500K", "1M"]) expect(option(name)).toBeEnabled();
    expect(screen.getByTestId("agent-selection-compaction-limit-room")).toHaveTextContent(
      "The conversation is 320k tokens. The lowest limit you can pick now is 400K.",
    );
  });

  it("greys out a limit equal to the conversation's size", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: SONNET,
        context: "current",
        currentSize: 400_000,
        openingLimit: "1m",
        onChange: vi.fn(),
      },
    });
    expect(option("Auto (400K) · Would compact now")).toBeDisabled();
    expect(option("400K · Would compact now")).toBeDisabled();
    expect(screen.getByTestId("agent-selection-compaction-limit-room")).toHaveTextContent(
      "The lowest limit you can pick now is 500K.",
    );
  });

  it("greys out nothing when the conversation's size is not known or every limit has room", async () => {
    const props = {
      harness: "claude_code" as const,
      selection: SONNET,
      context: "current" as const,
      openingLimit: "1m",
      onChange: vi.fn(),
    };
    const { rerender } = render(AgentSelectionEditor, { props });
    for (const currentSize of [null, 299_999]) {
      await rerender({ ...props, currentSize });
      expect(optionTexts()).toEqual(["Auto (400K)", "300K", "400K", "500K", "1M"]);
      for (const each of limitSelect().options) expect(each).toBeEnabled();
      expect(screen.queryByTestId("agent-selection-compaction-limit-room")).toBeNull();
    }
  });

  it("lets the opening limit be picked again though the conversation has reached it", async () => {
    const onChange = vi.fn();
    const props = {
      harness: "claude_code" as const,
      context: "current" as const,
      currentSize: 320_000,
      openingLimit: "300k",
      onChange,
    };
    const opening = { ...SONNET, compaction_limit: "300k" };
    const { rerender } = render(AgentSelectionEditor, { props: { ...props, selection: opening } });

    await fireEvent.change(limitSelect(), { target: { value: "500k" } });
    const picked = { ...SONNET, compaction_limit: "500k" };
    expect(onChange).toHaveBeenLastCalledWith(picked);
    await rerender({ ...props, selection: picked });

    expect(option("300K")).toBeEnabled();
    await fireEvent.change(limitSelect(), { target: { value: "300k" } });
    expect(onChange).toHaveBeenLastCalledWith(opening);
  });

  it("says no other limit can be picked when the conversation has reached all of them", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: SONNET,
        context: "current",
        currentSize: 990_000,
        openingLimit: "1m",
        onChange: vi.fn(),
      },
    });
    expect(option("1M")).toBeEnabled();
    expect(screen.getByTestId("agent-selection-compaction-limit-room")).toHaveTextContent(
      "The conversation is 990k tokens. No other limit can be picked until it is compacted.",
    );
  });

  it("says Auto is left when every size is reached and Auto's number is not known", () => {
    render(AgentSelectionEditor, {
      props: {
        harness: "claude_code",
        selection: { ...SONNET, model: "claude-unlisted" },
        context: "current",
        currentSize: 1_000_000,
        openingLimit: "1m",
        onChange: vi.fn(),
      },
    });
    expect(option("Auto")).toBeEnabled();
    expect(option("500K · Would compact now")).toBeDisabled();
    expect(screen.getByTestId("agent-selection-compaction-limit-room")).toHaveTextContent(
      "The conversation is 1M tokens. Auto can still be picked.",
    );
  });

  it("shows Auto for a model the size does not fit and leaves the size in the draft", async () => {
    const onChange = vi.fn();
    const props = { harness: "claude_code" as const, context: "start" as const, onChange };
    const { rerender } = render(AgentSelectionEditor, {
      props: {
        ...props,
        selection: { ...SONNET, model_choices: ["sonnet", "claude-sonnet-4-6"] },
      },
    });
    expect(limitSelect()).toHaveValue("1m");

    await fireEvent.change(screen.getByTestId("agent-selection-model-current"), {
      target: { value: "claude-sonnet-4-6" },
    });
    const draft = onChange.mock.lastCall?.[0] as AgentSelection;
    expect(draft).toMatchObject({ model: "claude-sonnet-4-6", compaction_limit: "1m" });
    await rerender({ ...props, selection: draft });
    expect(limitSelect()).toHaveValue("auto");
    expect(optionTexts()).toEqual(["Auto (200K)"]);

    await rerender({ ...props, selection: { ...draft, model: "sonnet" } });
    expect(limitSelect()).toHaveValue("1m");
  });
});
