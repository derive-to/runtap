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
