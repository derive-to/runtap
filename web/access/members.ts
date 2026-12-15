import { api } from "../api";

export type Recovery = { app: string; name: string; owners: string[] };
export type Group = { id: string; name: string; members: string[]; can_manage_members: boolean };
export type AppRole = "editor" | "user";
export const permission = (role: AppRole, verb = "Can") => verb + (role === "editor" ? " edit and deploy" : " run tools");
export type Member = { id: string; label: string; role: string; active: boolean; invited: boolean; invite_revision: string | null; revoked: boolean; recovery?: Recovery[] };

export function listMembers(signal?: AbortSignal) {
  return api<Member[]>("/api/members", "GET", undefined, signal);
}

export type Remaining = { role: AppRole; via: string[] };
export type GrantChange = { role: AppRole; remaining?: Remaining | null };
export const lostAccess = "Losing app access removes personal account links and agent grants for tools on that app.";
export const lostEditing = "Losing editor access unlinks shared accounts supplied by that editor and revokes their deployment tokens. Previously approved maintenance can resume if editing returns.";

export function impact({ role, remaining }: GrantChange, removing: boolean) {
  if (remaining === undefined) return permission(role);
  if (!remaining) return removing ? "Loses access" : permission(role, "Gains permission to");
  const via = new Intl.ListFormat("en").format(remaining.via);
  const kept = permission(remaining.role, removing ? "Can still" : "Can already") + " via " + via;
  if (role !== "editor" || remaining.role === "editor") return kept;
  return (removing ? "Loses editing" : "Gains editing") + " · " + kept;
}
