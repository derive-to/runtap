import type { App, Connection } from "./model";

export type Installation = App & {
  connection?: {total:number; linked:number; reconnect:number; optional?:boolean; tools?: Record<string, Connection>};
  without_account?: string[];
};

export function setupAction(connection?: Connection) {
  if (connection === "connect") return "Connect account";
  if (connection === "reconnect") return "Fix account access";
  if (connection === "may_use") return "Check account links";
}

export function connectionLabel({linked, total, reconnect, optional}: NonNullable<Installation["connection"]>) {
  if (reconnect) return "Fix account access";
  if (!linked) return "Connect account";
  if (!optional && linked < total) return linked + " of " + total + " linked";
  return "Connected";
}

export type AccountLink = { id: string; label: string; alternative?: boolean };
export type BotEdit = { before: Record<string, string>; enabled: string[]; installation: string | null };
export type Account = AccountLink & { provider: string; oauth: boolean; grants?: string[] };
export type OAuth = {
  version: string;
  configuration: string;
  client_authentication?: "none" | "client_secret_basic" | "client_secret_post";
  registration_endpoint: string | null;
  origin: string;
  provider: string;
  profile_endpoint: string | null;
  grant: string;
  scopes: string[];
  accounts: Account[];
  bots?: {installation: string; registration: string; account: string; grants: string[]; clients: string[]; workspace?: string}[];
  registration?: string;
  token_endpoint?: string;
  server?: { issuer: string; authorizationEndpoint: string; tokenEndpoint: string };
  discovered?: boolean;
  redirect_uri?: string;
  require_https_callback?: boolean;
  automatic?: boolean;
  clients?: { id: string; label: string; revision: number; personal: boolean; also_shared?: "everyone" | "groups" }[];
};

export function botConnection(label: string, service: string, workspace?: string) {
  const nickname = label !== service ? label : "";
  if (!workspace) return nickname || `${service} connection`;
  return nickname && nickname !== workspace ? workspace + " · " + nickname : workspace;
}

export function botNames(connections: (AccountLink & { savedName: string })[]) {
  return accountNames(connections.map(({ id, label, savedName }) => {
    const ambiguous = connections.some(other => other.label === label && other.savedName !== savedName);
    return { id, label: ambiguous && savedName !== label ? label + " · " + savedName : label };
  }));
}

export function accountNames(accounts: AccountLink[]) {
  const names = new Map(accounts.map(({ id, label }) => [id, label]));
  const key = (label: string) => label.trim().replace(/\s+/g, " ").toLowerCase();
  const used = new Set(["no account", "choose an account"]);
  const repeated = new Set<string>();
  for (const label of names.values()) {
    if (used.has(key(label))) repeated.add(key(label));
    used.add(key(label));
  }
  for (const [id, label] of names) {
    if (!repeated.has(key(label))) continue;
    const base = `${label} · ${id.slice(0, 8)}`;
    let name = base;
    for (let n = 2; used.has(key(name)); n++) name = `${base} (${n})`;
    names.set(id, name);
    used.add(key(name));
  }
  return ({ id, label }: AccountLink) => names.get(id) ?? label;
}
