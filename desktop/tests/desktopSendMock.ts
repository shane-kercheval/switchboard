import type { DesktopSendResult } from "$lib/api";
import type { AgentId, Attachment, SendId } from "$lib/types";

export class SendResultChannel {
  constructor(readonly onmessage: (result: DesktopSendResult) => void) {}
}

type Invoke = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

export async function mockGroupedSend(
  invoke: Invoke,
  args?: Record<string, unknown>,
): Promise<void> {
  const request = args?.request as {
    recipients: AgentId[];
    send_id: SendId;
    prompt: string;
    attachments: Attachment[];
  };
  const results = args?.results as SendResultChannel;
  await Promise.all(
    request.recipients.map(async (agentId) => {
      let outcome: DesktopSendResult["outcome"];
      try {
        const id = await invoke("send_message", {
          agentId,
          sendId: request.send_id,
          prompt: request.prompt,
          attachments: request.attachments,
        });
        outcome = { Ok: id as string };
      } catch (error) {
        outcome = { Err: error instanceof Error ? error.message : String(error) };
      }
      results.onmessage({ agent_id: agentId, outcome });
    }),
  );
}
