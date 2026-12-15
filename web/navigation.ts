import { createContext, type Component } from "svelte";

export const [getNavigation, setNavigation] = createContext<(path: string, mode?: "push" | "replace") => Promise<void>>();

const address = () => location.pathname + location.search;
let displayed = address();

export function addressChanged() {
  return displayed !== address();
}

export function commitAddress(url: URL | string, mode: "push" | "replace" | "pop" = "replace") {
  if (mode === "push") history.pushState(null, "", url);
  if (mode === "replace") history.replaceState(null, "", url);
  displayed = address();
}

const pages: Record<string, () => Promise<{ default: Component }>> = {
  "/apps": () => import("./apps/Apps.svelte"),
  "/catalog": () => import("./Catalog.svelte"),
  "/automations": () => import("./runs/Automations.svelte"),
  "/agents": () => import("./access/Connection.svelte"),
  "/accounts": () => import("./access/Accounts.svelte"),
  "/activity": () => import("./Activity.svelte"),
  "/approvals": () => import("./access/Approvals.svelte"),
  "/workspace": () => import("./access/Workspace.svelte"),
  "/profile": () => import("./access/Profile.svelte"),
};

export function destination(url: URL) {
  const path = url.pathname === "/" ? "/apps" : url.pathname;
  const request = path === "/approvals" && url.searchParams.has("request");
  const review = path === "/approvals" && !request;
  const view = url.searchParams.get("view");
  const load = path === "/device" ? () => import("./access/Device.svelte") : pages[path];
  const detail = path === "/apps" && !!url.searchParams.get("app");
  return { path, view, request, review, load, detail };
}

export function dashboardLink(event: MouseEvent) {
  if (event.defaultPrevented || event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const link = event.target instanceof Element && event.target.closest("a[href]");
  if (!(link instanceof HTMLAnchorElement) || link.target || link.hasAttribute("download")) return;
  const url = new URL(link.href);
  if (url.origin === location.origin && !url.hash && (url.pathname === "/" || Object.hasOwn(pages, url.pathname))) return url;
}
