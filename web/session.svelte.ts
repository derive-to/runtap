import { errorMessage, RequestError } from "./api";

export type Identity = {catalog?:string; subject: string; label: string; role: string; profile: string; origin: string};
export type Instance = {name: string; slug: string; hosted: boolean; icon_version: string | null};

export const session = $state({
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
