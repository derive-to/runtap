import { api, errorMessage, RequestError } from "./api";

export type Identity = {catalog?:string; subject: string; label: string; role: string; profile: string; origin: string};
export type Instance = {version: string; name: string; slug: string; hosted: boolean; icon_version: string | null};

type Inbox = {
  subject: string;
  tools: number;
  jobs: {id:string; app:string; tool:string; account_change?:string; workflow?:{id:string; step:string}}[];
  requests: ({ id: string; app: string; action: string } & (
    | { status: "pending"; name: string | null; command: string | null; decision_due_at: number; server_time: number }
    | { status: "uncertain" }
  ))[];
};
let revision = 0;
export async function refreshInbox() {
  const identity = session.user;
  const current = ++revision;
  try {
    const result = await api<Inbox>("/api/mcp/pending", "GET", undefined, AbortSignal.timeout(5000));
    if (identity !== session.user || current !== revision) return;
    if (identity?.subject !== result.subject) {
      session.user = undefined;
      session.message = "This browser switched accounts. Refresh to continue.";
      return;
    }
    session.inbox = result;
  } catch {
    if (identity === session.user && current === revision) session.inbox = null;
  }
}

export const session = $state({
  integrationOpen: false,
  inbox: undefined as Inbox | null | undefined,
  user: undefined as Identity | undefined,
  instance: undefined as Instance | undefined,
  message: "Checking your connection…",
  get operator() {
    return this.user?.role === "operator" || this.user?.role === "admin";
  },
});

export function report(error: unknown) {
  session.message = errorMessage(error);
}

export function accountActions() {
  const identity = session.user;
  const pending = $state<Record<string, boolean>>({});
  function fail(error: unknown) {
    if (identity !== session.user) return;
    if (error instanceof RequestError && error.status === 401) {
      session.user = undefined;
      session.message = "Your session ended. Sign in again to continue.";
    } else report(error);
  }
  async function action(key: string, operation: () => Promise<void>) {
    if (pending[key]) return;
    pending[key] = true;
    try { await operation(); }
    catch (error) { fail(error); }
    finally { delete pending[key]; }
  }
  return {pending, action, fail};
}
