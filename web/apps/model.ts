export type Version = { digest: string; source_revision: string; created_at?: number; git_commit?: string };
export type UnavailableApp = { id: string; name?: string; unavailable: true };
export type App = {
  page?: boolean;
  integration?: boolean;
  instance_entry?: string;
  catalog?: { feed: string; entry: string; release: string; origin?: string };
  id: string;
  name?: string;
  source_revision?: string | null;
  active?: Version | null;
  editable: boolean;
  owned: boolean;
  copied_from?: { app: string; git_commit?: string };
};
export type Connection = "no_account" | "may_use" | "shared" | "connected" | "choose" | "connect" | "reconnect";
export type Tool = { network?: { accounts: string[] }; name: string; description?: string; input: unknown; readOnly?: boolean };
export type AccountField = {
  title?: string;
  description?: string;
  secret?: boolean;
  required?: boolean;
  placeholder?: string;
};
export type Slot = {
  purpose?: string;
  authorization?: string;
  fields?: Record<string, AccountField>;
  placement?: { kind: string; [key: string]: unknown };
  guide?: string;
  scope: "app" | "personal";
  origin: string;
  provider?: string;
  many?: boolean;
  health?: boolean;
  oauth?: unknown;
};
export type BotPermission = {
  name: string; account?: {id: string; label: string}; installation?: string;
  owned?: boolean; workspace?: string; identity?: string; reconnect: boolean;
};
export type Manifest = {
  digest: string;
  name?: string;
  page?: unknown;
  tools: Tool[];
  connections?: Record<string, Connection>;
  bot?: BotPermission[];
  replacements?: string[];
  accounts: Record<string, Slot>;
  webhooks?: Record<string, { account: string; config: unknown }>;
  workflows?: Record<string, { description?: string; input: unknown }>;
  schedules?: Record<string, unknown>;
};

export type Failure = (error: unknown) => void;

export const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);

export function displayName(name: string) {
  return name.replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ").trim()
    .replace(/\b(id|url|api)\b/gi, word => word.toUpperCase())
    .replace(/^./, c => c.toUpperCase()) || name;
}

export function labelsFor(names: string[], labels = names.map(displayName)) {
  return new Set(labels).size === names.length ? labels : names;
}
