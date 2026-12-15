import { api } from "../api";
import type { Installation } from "../apps/account";
import type { App, UnavailableApp } from "../apps/model";
import type { CatalogEntry } from "../Catalog.svelte";
import { session } from "../session.svelte";
import { searchCatalog } from "./search";

export type InstallationEntry = Installation | UnavailableApp;
export type InstalledRow = { app: Installation; entry?: CatalogEntry; update?: CatalogEntry; tool?: string };

function newer(candidate: string, active: string) {
  const a = candidate.split(".").map(BigInt), b = active.split(".").map(BigInt);
  return a[0] !== b[0] ? a[0] > b[0] : a[1] !== b[1] ? a[1] > b[1] : a[2] > b[2];
}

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

export function directory(apps: Installation[], entries: CatalogEntry[], feed: string | undefined, home: boolean) {
  const listings = new Map(entries.map(entry => [entry.id, entry]));
  const byEntry = new Map<string, InstalledRow[]>();
  const active = [];
  for (const app of apps) {
    const alias = feed && installedEntry(app, feed);
    const entry = alias ? listings.get(alias) : undefined;
    if (!entry && (!home || !app.integration)) continue;
    const update = entry && app.catalog && newer(entry.release, app.catalog.release) ? entry : undefined;
    const row = { app, entry, update };
    if (entry) {
      const group = byEntry.get(entry.id) ?? [];
      group.push(row);
      byEntry.set(entry.id, group);
    }
    const tools = Object.keys(app.connection?.tools ?? {});
    active.push({
      row, alias, id: app.id, title: app.name ?? entry?.title ?? app.id,
      description: entry?.description ?? "", category: entry?.category,
      capabilities: update ? [...new Set([...tools, ...(update.capabilities ?? [])])] : tools,
      without_account: app.without_account,
    });
  }
  const available = entries.filter(entry => !byEntry.has(entry.id));
  const all = [...active, ...available];
  return {
    byEntry,
    search(query: string) {
      const rows: InstalledRow[] = [];
      const filtered: {entry: CatalogEntry; tool?: string}[] = [];
      for (const {entry, tool} of searchCatalog(all, query)) {
        if ("row" in entry) rows.push({ ...entry.row, tool });
        else filtered.push({entry, tool});
      }
      return { rows, filtered };
    },
  };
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
