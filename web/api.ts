export class RequestError extends Error {
  constructor(public status: number, message?: string, public details?: Record<string, unknown>) {
    super(message || ({
      401: "Sign in again to continue.",
      403: "You don’t have access. Ask the owner to check your permissions.",
      404: "This item is unavailable. Refresh to see what’s still accessible.",
      429: "Too many requests. Wait a moment before trying again.",
    }[status] ?? `The request failed (${status}). Check your connection and refresh to see what changed.`));
  }
}

let browser: string | undefined;

export function bindBrowser(id?: string) {
  browser = id;
}

export async function api<T = void>(
  path: string, method = "GET", data?: unknown, signal?: AbortSignal, headers?: Record<string, string>
): Promise<T> {
  const jsonBody = data !== undefined && !(data instanceof Blob);
  const response = await fetch(path, {
    method, signal, body: jsonBody ? JSON.stringify(data) : data,
    headers: {
      ...(jsonBody && { "Content-Type": "application/json" }),
      ...(browser && { "X-Runtap-Session": browser }),
      ...headers,
    },
  });
  const json = response.headers.get("content-type")?.includes("application/json");
  if (!response.ok) {
    const error = json && await response.json().catch(() => undefined);
    throw new RequestError(response.status, error?.error, error);
  }
  return json ? response.json() : undefined as T;
}

export const appUrl = (app: string) => "/apps?" + new URLSearchParams({ app });
export const toolUrl = (app: string, tool: string, view = "tools") =>
  appUrl(app) + "&" + new URLSearchParams({ view, tool });
export const appPageUrl = (app: string) => "/apps/" + encodeURIComponent(app) + "/page";
export function runsUrl(app: string, run?: string, schedule?: string) {
  const query = new URLSearchParams({ app, view: "runs" });
  if (run) query.set("run", run);
  if (schedule) query.set("schedule", schedule);
  return "/apps?" + query;
}
export const workflowUrl = (app: string, id: string) => runsUrl(app, "workflow-" + id);
export function workflowTarget() {
  const run = new URLSearchParams(location.search).get("run") ?? "";
  return /^workflow-([a-f0-9]{32})$/.exec(run)?.[1];
}
export const appPath = (id: string) => "/api/apps/" + encodeURIComponent(id);
export const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);
