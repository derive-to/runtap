import { api } from "../api";
import type { Installation } from "../apps/account";
import type { App, UnavailableApp } from "../apps/model";
import type { CatalogEntry } from "../Catalog.svelte";
import { session } from "../session.svelte";

export type InstallationEntry = Installation | UnavailableApp;

export function installationStatus(entries: InstallationEntry[]) {
  const installed: Installation[] = [];
  const unavailable = new Map<string, string>();
  for (const app of entries) {
    if ("unavailable" in app) unavailable.set(app.id, app.name ? `${app.name} (${app.id})` : app.id);
    else installed.push(app);
  }
  const warning = unavailable.size
    ? `Installation details are temporarily unavailable for ${[...unavailable.values()].join(", ")}.`
    : "";
  return { installed, unavailable, warning };
}

export function installedEntry(app: App, feed: string) {
  return app.catalog?.feed === feed ? app.catalog.entry
    : session.user?.catalog === feed ? app.instance_entry : undefined;
}

export function localCatalog(visible: () => App[] | null | undefined) {
  let entries = $state.raw<Map<string, CatalogEntry>>();
  const needed = $derived(visible()?.some(app => installedEntry(app, "local")));
  $effect(() => {
    if (!needed || entries) return;
    const controller = new AbortController();
    void api<CatalogEntry[]>("/api/catalog?feed=local", "GET", undefined, controller.signal)
      .then(items => entries = new Map(items.map(item => [item.id, item])))
      .catch(() => {});
    return () => controller.abort();
  });
  return (app: App) => entries?.get(installedEntry(app, "local") ?? "");
}
