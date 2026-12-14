import { api } from "../api";

export type Recovery = { app: string; name: string; owners: string[] };
export type Group = { id: string; name: string; members: string[]; can_manage_members: boolean };
export type AppRole = "editor" | "user";
export const permission = (role: AppRole, verb = "Can") => verb + (role === "editor" ? " edit and deploy" : " run tools");
export type Member = { id: string; label: string; role: string; active: boolean; invited: boolean; revoked: boolean; recovery?: Recovery[] };

export async function listMembers(signal?: AbortSignal) {
  const members = await api<Member[]>("/api/members", "GET", undefined, signal);
  const names = new Map<string, number>();
  for (const { label } of members) names.set(label, 1 + (names.get(label) ?? 0));
  return members.map(member => names.get(member.label) === 1 ? member : {
    ...member, label: member.label + " · " + member.id.slice(0, 8),
  });
}
