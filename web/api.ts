export class RequestError extends Error {
  constructor(public status: number, message?: string) {
    super(message ?? `Request failed (${status}).`);
  }
}

export async function api<T = void>(
  path: string, method = "GET", data?: unknown, signal?: AbortSignal, headers?: Record<string, string>
): Promise<T> {
  const response = await fetch(path, {
    method, signal, body: JSON.stringify(data),
    headers: data === undefined ? headers : { "Content-Type": "application/json", ...headers },
  });
  const json = response.headers.get("content-type")?.includes("application/json");
  if (!response.ok) {
    const error = json && await response.json().catch(() => undefined);
    throw new RequestError(response.status, error?.error);
  }
  return json ? response.json() : undefined as T;
}

export const appUrl = (app: string) => "/apps?" + new URLSearchParams({ app });
export const appPath = (id: string) => "/api/apps/" + encodeURIComponent(id);
export const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);
