import { observeUsage } from "$lib/state/harnessUsage.svelte";

export function seedAntigravityUsage(): void {
  const now = Date.now();
  const reset = (hours: number): string => new Date(now + hours * 3600_000).toISOString();
  observeUsage("antigravity", {
    observed_at: new Date(now).toISOString(),
    payload: {
      groups: [
        {
          name: "Gemini Models",
          buckets: [
            { id: "gemini-5h", window: "5h", remaining_fraction: 0.62, reset_time: reset(3) },
            {
              id: "gemini-weekly",
              window: "weekly",
              remaining_fraction: 0.29,
              reset_time: reset(72),
            },
          ],
        },
        {
          name: "Claude and GPT models",
          buckets: [
            { id: "3p-5h", window: "5h", remaining_fraction: 0.8, reset_time: reset(4) },
            { id: "3p-weekly", window: "weekly", remaining_fraction: 0.55, reset_time: reset(120) },
          ],
        },
      ],
    },
  });
}
