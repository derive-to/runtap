import { api } from "../api";
import { panel } from "./panel.svelte";

type Step = { id: string; app_id: string; tool: string; state: string };
export type Workflow = { id: string; steps: Step[]; state: string; created_at: number };
export type PlanStep = { app_id: string; app_name?: string; tool: string; version: string; retired: boolean; approval_required: boolean };

export function workflowRuns(base: () => string, denied: () => void) {
  return panel(() => api<Workflow[]>(base() + "/workflows"), items =>
    items.some(item => ["running", "waiting", "cancelling"].includes(item.state)) ? 4000 : undefined,
    denied
  );
}
