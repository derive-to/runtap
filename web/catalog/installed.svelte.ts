import { api } from "../api";
import type { App } from "../apps/model";
import type { CatalogEntry } from "../Catalog.svelte";
import { session } from "../session.svelte";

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
