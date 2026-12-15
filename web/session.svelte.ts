import { onDestroy } from "svelte";
import type { PlanPosition } from "./runs/workflows";
import { api, errorMessage, RequestError } from "./api";
import { pushToast, type ToastTone } from "./ui/toast.svelte.js";

export type Identity = {catalog?:string; browser: string; subject: string; label: string; role: string; profile: string; local_profile: string | null; origin: string; restoring: boolean};
export type Instance = {version: string; name: string; hosted: boolean; sso: boolean; icon_version: number | null};

export type DecisionTime = { decision_due_at: number; server_time: number };
export const refreshAt = (time: DecisionTime, started: number) => started + (time.decision_due_at - time.server_time);

type Inbox = {
  subject: string;
  tools: number;
  jobs: {id:string; app:string; tool:string; version_unavailable?:boolean; account_change?:string; plan?:PlanPosition; workflow?:{id:string; step:string}}[];
  requests: ({ id: string; app: string; action: string } & (
    | ({ status: "pending"; name: string | null; command: string | null; tool_count?: number; edit?: boolean } & DecisionTime)
    | { status: "uncertain" }
  ))[];
};
type InboxSnapshot = Inbox & { started: number };

export function expireRequests(inbox: InboxSnapshot) {
  const now = Date.now();
  inbox.requests = inbox.requests.filter(item => item.status !== "pending" || refreshAt(item, inbox.started) > now);
}

let revision = 0;
export async function refreshInbox() {
  const identity = session.user;
  const current = ++revision;
  const started = Date.now();
  try {
    const result = await api<Inbox>("/api/mcp/pending", "GET", undefined, AbortSignal.timeout(5000));
    if (identity !== session.user || current !== revision) return;
    if (identity?.subject !== result.subject) {
      session.user = undefined;
      session.message = "This browser switched accounts. Refresh to continue.";
      return;
    }
    const inbox = { ...result, started };
    expireRequests(inbox);
    session.inbox = inbox;
    return inbox;
  } catch (error) {
    if (identity !== session.user || current !== revision) return;
    session.inbox = null;
    if (error instanceof RequestError && error.status === 401) {
      session.user = undefined;
      session.message = "Your session ended. Sign in again to continue.";
    }
  }
}

let currentMessage = $state("Checking your connection…");

function inferTone(text: string): ToastTone {
  if (/(approved|saved|connected|deployed|activated|copied|scheduled|renamed|replaced|revoked|deleted|unlinked|updated|cancelled|removed|now owns)/i.test(text)) {
    return "success";
  }
  if (/(ended|expired|could not|couldn’t|failed|denied|switched accounts|invalid)/i.test(text)) {
    return "error";
  }
  return "info";
}

export const session = $state({
  inbox: undefined as InboxSnapshot | null | undefined,
  user: undefined as Identity | undefined,
  instance: undefined as Instance | undefined,
  get message() {
    return currentMessage;
  },
  set message(value: string) {
    currentMessage = value;
    if (this.user && value && value !== `Signed in as ${this.user.label}.`) {
      pushToast(value, inferTone(value));
    }
  },
  get operator() {
    return this.user?.role === "operator" || this.user?.role === "admin";
  },
});

export function notify(text: string, tone: ToastTone = "info") {
  currentMessage = text;
  if (session.user) pushToast(text, tone);
}

export function report(error: unknown) {
  const text = errorMessage(error);
  currentMessage = text;
  if (session.user) pushToast(text, "error");
}

let visit = new AbortController();
export function beginVisit() {
  visit.abort();
  visit = new AbortController();
  return visit.signal;
}

export function pageSignal() {
  const life = new AbortController();
  onDestroy(() => life.abort());
  return AbortSignal.any([visit.signal, life.signal]);
}

export function accountActions() {
  const identity = session.user;
  const signal = pageSignal();
  const pending = $state<Record<string, boolean>>({});
  function fail(error: unknown) {
    if (signal.aborted || identity !== session.user) return;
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
  return {pending, action, fail, signal};
}
