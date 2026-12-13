import { api } from "../api";

export type Recovery = { app: string; name: string; owners: string[] };
export type Member = { id: string; label: string; role: string; active: boolean; revoked: boolean; recovery?: Recovery[] };

export async function listMembers(signal?: AbortSignal) {
  const members = await api<Member[]>("/api/members", "GET", undefined, signal);
  const names = new Map<string, number>();
  for (const { label } of members) names.set(label, 1 + (names.get(label) ?? 0));
  return members.map(member => names.get(member.label) === 1 ? member : {
    ...member, label: member.label + " · " + member.id.slice(0, 8),
  });
}
