<script lang="ts">
  import { tick } from "svelte";
  import {
    Activity, AppWindow, Blocks, Cable, CalendarClock, CircleUserRound, KeyRound,
    LayoutGrid, ListChecks, Monitor, Moon, Search, Sun, Users,
  } from "@lucide/svelte";
  import { api, appPageUrl, appUrl } from "../api";
  import { getNavigation } from "../navigation";
  import { session } from "../session.svelte";
  import { theme } from "../theme.svelte";
  import { onTopic } from "../events.svelte";
  import type { App, UnavailableApp } from "../apps/model";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  type CommandItem = {
    id: string;
    label: string;
    subtitle?: string;
    group: "Navigate" | "Apps" | "Integrations" | "Appearance";
    keywords?: string;
    icon: typeof LayoutGrid;
    run: () => void;
  };

  const navigate = getNavigation();
  let query = $state("");
  let activeIndex = $state(0);
  let inputRef = $state<HTMLInputElement>();
  let installed = $state<App[]>([]);
  let loaded = $state(false);
  let loading = $state(false);

  async function loadApps() {
    if (!session.user || loading) return;
    loading = true;
    try {
      const result = await api<(App | UnavailableApp)[]>("/api/apps", "GET", undefined, AbortSignal.timeout(4000));
      installed = result.filter((item): item is App => !("unavailable" in item));
      loaded = true;
    } catch { /* keep cached list */ }
    finally { loading = false; }
  }

  $effect(() => {
    if (!session.user) {
      installed = [];
      loaded = false;
      return;
    }
    return onTopic(["apps"], () => {
      if (loaded) void loadApps();
    });
  });

  $effect(() => {
    if (!open) return;
    query = "";
    activeIndex = 0;
    if (!loaded && session.user) void loadApps();
    void tick().then(() => inputRef?.focus());
  });

  function jump(href: string) {
    open = false;
    void navigate(href, "push");
  }

  const allItems = $derived.by((): CommandItem[] => {
    const routes: CommandItem[] = [
      { id: "nav:apps", label: "Apps", subtitle: "Browse apps and integrations", group: "Navigate", icon: LayoutGrid, run: () => jump("/apps") },
      { id: "nav:catalog", label: "Catalog", subtitle: "Browse and install integrations", group: "Navigate", keywords: "catalog install add integration", icon: Blocks, run: () => jump("/catalog") },
      { id: "nav:automations", label: "Automations", subtitle: "Scheduled runs and workflows", group: "Navigate", icon: CalendarClock, run: () => jump("/automations") },
      { id: "nav:agents", label: "Agents", subtitle: "Connect MCP agents and CLI tools", group: "Navigate", keywords: "mcp agents grants connection", icon: Cable, run: () => jump("/agents") },
      { id: "nav:accounts", label: "Accounts", subtitle: "Connected provider accounts and OAuth apps", group: "Navigate", keywords: "accounts oauth tokens", icon: KeyRound, run: () => jump("/accounts") },
      { id: "nav:approvals", label: "Approvals", subtitle: "Pending tool calls and agent requests", group: "Navigate", keywords: "inbox review", icon: ListChecks, run: () => jump("/approvals") },
      { id: "nav:activity", label: "Activity", subtitle: "Recent tool runs and traces", group: "Navigate", keywords: "logs traces diagnostics", icon: Activity, run: () => jump("/activity") },
      ...(session.operator ? [{ id: "nav:workspace", label: "Workspace", subtitle: "Members, invitations and settings", group: "Navigate" as const, keywords: "team admin users", icon: Users, run: () => jump("/workspace") }] : []),
      { id: "nav:profile", label: "Your profile", subtitle: session.user?.label, group: "Navigate", icon: CircleUserRound, run: () => jump("/profile") },
    ];

    const appItems: CommandItem[] = installed.map(item => {
      const name = item.name ?? item.id;
      const isIntegration = !!item.integration;
      return {
        id: "app:" + item.id,
        label: name,
        subtitle: item.id !== name ? item.id : isIntegration ? "Integration" : item.page ? "App page" : "App",
        group: isIntegration ? "Integrations" : "Apps",
        keywords: `${item.id} ${item.name ?? ""}`,
        icon: isIntegration ? Blocks : AppWindow,
        run: () => {
          open = false;
          if (item.page && !session.user?.restoring) {
            location.assign(appPageUrl(item.id));
          } else {
            void navigate(appUrl(item.id), "push");
          }
        },
      };
    });

    const themeItems: CommandItem[] = [
      { id: "theme:light", label: "Light theme", subtitle: theme.preference === "light" ? "Active" : "Switch to light mode", group: "Appearance", keywords: "theme dark light", icon: Sun, run: () => { theme.set("light"); open = false; } },
      { id: "theme:dark", label: "Dark theme", subtitle: theme.preference === "dark" ? "Active" : "Switch to dark mode", group: "Appearance", keywords: "theme dark light", icon: Moon, run: () => { theme.set("dark"); open = false; } },
      { id: "theme:system", label: "System theme", subtitle: theme.preference === "system" ? `Active (${theme.resolved})` : "Follow OS appearance", group: "Appearance", keywords: "theme auto os", icon: Monitor, run: () => { theme.set("system"); open = false; } },
    ];

    return [...routes, ...appItems, ...themeItems];
  });

  const filtered = $derived.by(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!terms.length) return allItems;
    return allItems.filter(item => {
      const hay = `${item.label} ${item.subtitle ?? ""} ${item.group} ${item.keywords ?? ""}`.toLowerCase();
      return terms.every(term => hay.includes(term));
    });
  });

  const layout = $derived.by(() => {
    const order: CommandItem["group"][] = ["Navigate", "Apps", "Integrations", "Appearance"];
    const buckets = new Map<CommandItem["group"], CommandItem[]>();
    for (const item of filtered) {
      const list = buckets.get(item.group) ?? [];
      list.push(item);
      buckets.set(item.group, list);
    }
    const items: CommandItem[] = [];
    const sections: { group: CommandItem["group"]; entries: { item: CommandItem; flatIndex: number }[] }[] = [];
    for (const group of order) {
      const list = buckets.get(group);
      if (!list?.length) continue;
      const entries = list.map(item => {
        const flatIndex = items.length;
        items.push(item);
        return { item, flatIndex };
      });
      sections.push({ group, entries });
    }
    return { sections, items };
  });
  const grouped = $derived(layout.sections);
  const flatItems = $derived(layout.items);

  $effect(() => {
    if (activeIndex >= flatItems.length) activeIndex = Math.max(0, flatItems.length - 1);
  });

  $effect(() => {
    if (!open) return;
    const current = flatItems[activeIndex];
    if (!current) return;
    void tick().then(() => {
      document.getElementById(`cmd-${current.id}`)?.scrollIntoView({ block: "nearest" });
    });
  });

  function onGlobalKey(event: KeyboardEvent) {
    if (!session.user) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
      event.preventDefault();
      open = !open;
      return;
    }
    if (!open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      open = false;
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      if (flatItems.length) activeIndex = (activeIndex + 1) % flatItems.length;
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (flatItems.length) activeIndex = (activeIndex - 1 + flatItems.length) % flatItems.length;
    } else if (event.key === "Enter" && flatItems[activeIndex]) {
      event.preventDefault();
      flatItems[activeIndex].run();
    }
  }
</script>

<svelte:window onkeydown={onGlobalKey} />

{#if open}
  <div
    class="fixed inset-0 z-(--z-modal) flex items-start justify-center bg-black/50 px-4 pt-[12vh]"
    role="presentation"
    onpointerdown={event => { if (event.target === event.currentTarget) open = false; }}
  >
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Quick jump command palette"
      class="flex w-full max-w-lg flex-col overflow-hidden rounded-xl bg-card text-card-foreground shadow-(--elevation-popover)"
    >
      <div class="flex items-center gap-2.5 border-b px-3.5 py-2.5">
        <Search size={16} class="shrink-0 text-muted-foreground" aria-hidden="true" />
        <input
          bind:this={inputRef}
          type="text"
          bind:value={query}
          placeholder="Jump to a page, app, integration or setting…"
          aria-label="Search commands"
          aria-autocomplete="list"
          aria-controls="command-results"
          aria-activedescendant={flatItems[activeIndex] ? `cmd-${flatItems[activeIndex].id}` : undefined}
          class="h-8 w-full bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground"
        />
        <kbd class="hidden shrink-0 rounded border bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground sm:inline-block">Esc</kbd>
      </div>
      <div id="command-results" role="listbox" class="thin-scroll max-h-[min(56vh,420px)] overflow-y-auto p-1.5">
        {#if grouped.length}
          {#each grouped as section (section.group)}
            <div class="mb-1 last:mb-0">
              <div class="px-2.5 pt-2 pb-1 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">{section.group}</div>
              {#each section.entries as { item, flatIndex } (item.id)}
                {@const Icon = item.icon}
                {@const isSelected = flatIndex === activeIndex}
                <button
                  id={`cmd-${item.id}`}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  class={[
                    "flex min-h-9 w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-sm transition-colors",
                    isSelected ? "bg-accent text-foreground" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                  ]}
                  onpointerenter={() => { activeIndex = flatIndex; }}
                  onclick={item.run}
                >
                  <Icon size={15} class={isSelected ? "text-primary" : "text-muted-foreground"} aria-hidden="true" />
                  <span class="min-w-0 flex-1 truncate font-medium text-foreground">{item.label}</span>
                  {#if item.subtitle}
                    <span class="max-w-[45%] truncate text-xs text-muted-foreground">{item.subtitle}</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/each}
        {:else}
          <p class="py-10 text-center text-sm text-muted-foreground">No matching destinations.</p>
        {/if}
      </div>
      <div class="flex items-center justify-between border-t bg-paper/70 px-3.5 py-2 text-[11px] text-muted-foreground">
        <span>Use ↑↓ to navigate, Enter to open</span>
        <span class="font-mono">⌘K</span>
      </div>
    </div>
  </div>
{/if}
