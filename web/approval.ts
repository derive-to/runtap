import { api } from "./api";
import { grantName, grantReference, type Grant } from "./access/client-scope";
import type { Destinations } from "./ActionPreview.svelte";

export function approvalGrants(signal?: AbortSignal) {
  const timeout = AbortSignal.timeout(5000);
  return api<Grant[]>("/api/mcp/grants", "GET", undefined, signal ? AbortSignal.any([signal, timeout]) : timeout)
    .catch(() => []);
}

export function requestedBy(id: string, grants: Grant[]) {
  if (id === "CLI" || id === "Dashboard") return id;
  const grant = grants.find(item => item.id === id);
  if (!grant) return "Agent · " + id.slice(0, 12);
  return [grantName(grant), grantReference(grant, grants)].filter(Boolean).join(" · ");
}

export type Review = {
  app: string; tool: string; state: "waiting" | "running" | "succeeded" | "uncertain" | "denied"; id: string; input: unknown; input_json: string;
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
