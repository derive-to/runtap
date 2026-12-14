import type { Grant } from "./client-scope";

export function activeGrants(source: () => Grant[]) {
  let now = $state(Date.now());
  const current = $derived(source().filter(grant => grant.expires_at > now));
  $effect(() => {
    if (!current.length) return;
    const next = Math.min(...current.map(grant => grant.expires_at));
    const timer = setTimeout(() => now = Date.now(), Math.max(1, Math.min(next - Date.now(), 2_147_483_647)));
    return () => clearTimeout(timer);
  });
  return () => current;
}

export function workspaceGrants(grants: Grant[], url: string) {
  return grants.filter(grant => grant.workspace && (grant.transport === "stdio" || grant.audience === url));
}
