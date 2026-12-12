import { api } from "./api";

export const approvalPath = (id: string) => "/api/mcp/approvals/" + encodeURIComponent(id);

export async function followApproval(id: string, signal: AbortSignal, attempts: number) {
  while (attempts-- > 0) {
    signal.throwIfAborted();
    const outcome = await api<{state:string; result?:unknown; input_json?: string}>(approvalPath(id), "GET", undefined, signal);
    if (outcome.state !== "running") return outcome;
    await new Promise(resolve => setTimeout(resolve,250));
  }
  throw new Error("The tool is still running. Check Activity for its result.");
}
