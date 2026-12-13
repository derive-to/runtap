import { api } from "./api";
import type { Destinations } from "./ActionPreview.svelte";

export type Review = {
  app: string; tool: string; state: string; id: string; input: unknown; input_json: string;
  destinations?: Destinations; result?: unknown;
} & ({ result_omitted: true; message: string } | { result_omitted?: false });

export const approvalPath = (id: string) => "/api/mcp/approvals/" + encodeURIComponent(id);

export async function followApproval(id: string, signal: AbortSignal, attempts: number) {
  while (attempts-- > 0) {
    signal.throwIfAborted();
    const outcome = await api<Review>(approvalPath(id), "GET", undefined, signal);
    if (outcome.state !== "running") return outcome;
    await new Promise(resolve => setTimeout(resolve,250));
  }
  throw new Error("The tool is still running. Check Activity for its result.");
}
