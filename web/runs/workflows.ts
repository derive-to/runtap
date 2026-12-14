import { appUrl } from "../api";
import { panel } from "./panel.svelte";

export type PlanPosition = { name?: string; step: number; total: number };

export function planLabel({name, step, total}: PlanPosition) {
  return [name, total > 1 ? `Step ${step} of ${total}` : ""].filter(Boolean).join(" · ");
}

export type AccountChange = "relink" | "replace";
export type AccountIssue = { version_unavailable?: boolean; account_change?: AccountChange; account_purpose?: string; current_label?: string };
export const accountUrl = (app: string, purpose: string) =>
  appUrl(app) + "&" + new URLSearchParams({ view: "access", purpose });

export function recovery(change: AccountChange, schedule = false) {
  if (change === "relink") return "Restore the original account link.";
  return schedule ? "Ask your agent to update this schedule with the current account." : "Cancel this run and request a new one with the current account.";
}

type Step = AccountIssue & { waiting_for_input?: boolean; id: string; app_id: string; version: string; tool: string; state: string; provider_error?: string };
export type Workflow = { id: string; steps: Step[]; state: string; created_at: number };
export type PlanStep = {
  app_id: string; app_name?: string; tool: string; version: string; retired: boolean; approval_required: boolean;
  accounts?: {slot: string; label: string | null; current_label?: string; change?: AccountChange; hint: string}[];
};

export function workflowRuns(base: () => string, denied: () => void) {
  return panel(get => get<Workflow[]>(base() + "/workflows"), items =>
    items.some(item => ["running", "waiting", "cancelling"].includes(item.state)) ? 4000 : undefined,
    denied
  );
}
