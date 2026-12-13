export type ToolName = { app: string; tool: string };
export type EventName = { app: string; event: string };
export type AppToolMode = "all" | "read_only";
export type AppScope = { app: string; mode: AppToolMode };
export type AccessScope = { tools: ToolName[]; app_tools?: AppScope[] };
export type Inventory = [id: string, label: string][];

export const appToolModes = {
  "": "Specific tools or no access",
  all: "All tools",
  read_only: "Read-only tools",
} as const;

export function qualifiedNames(text: string) {
  if (!text.trim()) return [];
  return text.split(",").map(entry => {
    const name = entry.trim();
    const dot = name.indexOf(".");
    if (dot < 1 || dot === name.length - 1) throw new Error("Use names in app.name form, separated by commas.");
    return { app: name.slice(0, dot), name: name.slice(dot + 1) };
  });
}

export function toolScopeLabel({ tools, app_tools = [] }: AccessScope) {
  return [
    ...tools.map(({ app, tool }) => `${app}.${tool}`),
    ...app_tools.map(({ app, mode }) => `${app} (${appToolModes[mode]})`),
  ].join(", ");
}

export function appToolSelection(tools: ToolName[], app_tools: AppScope[]) {
  if (tools.some(({ app }) => app_tools.some(scope => scope.app === app))) {
    throw new Error("Choose app-wide access or specific tools for each app.");
  }
  return { tools, app_tools };
}

export function clientAlias(id: string) {
  return "runtap-" + id.slice(0, 8);
}

export type Permissions = { schedule: boolean; read: boolean; subscribe: boolean };
export type Grant = AccessScope & {
  needs_review?: string[];
  unverified?: string[];
  workspace?: boolean;
  maintenance?: string[];
  id: string;
  client?: string;
  client_id?: string;
  permissions: Permissions;
  transport: string;
  audience: string;
  expires_at: number;
};

export function grantName(grant: Grant) {
  return grant.client || (grant.transport === "stdio" ? "Local stdio" : "Unlinked HTTP token");
}

export function serviceAccess(grants: Grant[]) {
  const services = new Map<string, Map<Grant, string[]>>();
  function add(app: string, grant: Grant, access: string) {
    const agents = services.get(app) ?? new Map<Grant, string[]>();
    if (!agents.has(grant)) agents.set(grant, []);
    agents.get(grant)!.push(access);
    services.set(app, agents);
  }
  for (const grant of grants) {
    for (const app of grant.unverified ?? []) add(app, grant, "Couldn’t verify tools · Retry later");
    for (const app of grant.needs_review ?? []) add(app, grant, "Version changed · Review tools again");
    for (const {app, tool} of grant.tools) add(app, grant, tool);
    for (const {app, mode} of grant.app_tools ?? []) add(app, grant, appToolModes[mode]);
    for (const app of grant.maintenance ?? []) add(app, grant, "Source and schedules");
  }
  return services;
}

export function hasWorkspaceAccess(grants: Grant[], url: string) {
  return grants.some(grant => grant.workspace && grant.expires_at > Date.now()
    && (grant.transport === "stdio" || grant.audience === url));
}
