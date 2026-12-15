<script lang="ts">
  import { FileCode, FileJson, FileText, Folder, GitCommitHorizontal, Search, Layers } from "@lucide/svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import CodeBlock from "../ui/code-block.svelte";
  import Input from "../ui/input.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import { onMount } from "svelte";
  import { api, appPath, RequestError } from "../api";
  import { pageSignal } from "../session.svelte";
  import { onTopic } from "../events.svelte";
  import type { App, Failure } from "./model";

  type SourceFile = { path: string; base64: string };
  type SourceBundle = { revision: string; git_commit?: string | null; files: SourceFile[] };

  let { app, onError }: { app: App; onError: Failure } = $props();

  const signal = pageSignal();
  let bundle = $state<SourceBundle | null>();
  let loadError = $state("");
  let loading = $state(true);
  let selectedPath = $state("");
  let filter = $state("");
  let generation = 0;

  function decodeBase64(b64: string): { text?: string; binary: boolean; bytes: number } {
    try {
      const raw = atob(b64);
      const bytes = new Uint8Array(raw.length);
      for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
      // Detect likely binary files via NUL bytes in first 8KB
      const checkLen = Math.min(bytes.length, 8192);
      for (let i = 0; i < checkLen; i++) {
        if (bytes[i] === 0) return { binary: true, bytes: bytes.length };
      }
      const text = new TextDecoder("utf-8", { fatal: false }).decode(bytes);
      return { text, binary: false, bytes: bytes.length };
    } catch {
      return { binary: true, bytes: 0 };
    }
  }

  function formatBytes(bytes: number) {
    if (bytes < 1024) return `${bytes} B`;
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }

  const sortedFiles = $derived.by(() => {
    if (!bundle) return [];
    return [...bundle.files].sort((a, b) => {
      const aRoot = !a.path.includes("/");
      const bRoot = !b.path.includes("/");
      if (aRoot !== bRoot) return aRoot ? -1 : 1;
      if (a.path === "app.ts") return -1;
      if (b.path === "app.ts") return 1;
      return a.path.localeCompare(b.path);
    });
  });

  const visibleFiles = $derived.by(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return sortedFiles;
    return sortedFiles.filter(f => f.path.toLowerCase().includes(q));
  });

  const activeFile = $derived(sortedFiles.find(f => f.path === selectedPath) ?? sortedFiles[0]);
  const decoded = $derived(activeFile ? decodeBase64(activeFile.base64) : undefined);

  function iconFor(path: string) {
    const ext = path.split(".").pop()?.toLowerCase();
    if (ext === "json" || ext === "jsonc") return FileJson;
    if (ext === "md" || ext === "txt") return FileText;
    return FileCode;
  }

  async function load() {
    const current = ++generation;
    loading = true;
    loadError = "";
    try {
      const data = await api<SourceBundle>(appPath(app.id) + "/source", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(10000)]));
      if (signal.aborted || current !== generation) return;
      bundle = data;
      if (!data.files.some(f => f.path === selectedPath)) {
        const preferred = data.files.find(f => f.path === "app.ts") ?? data.files[0];
        selectedPath = preferred?.path ?? "";
      }
    } catch (error) {
      if (signal.aborted || current !== generation) return;
      if (error instanceof RequestError && error.status === 404) {
        bundle = null;
      } else {
        loadError = error instanceof Error ? error.message : "Could not load app source.";
        onError(error);
      }
    } finally {
      if (!signal.aborted && current === generation) loading = false;
    }
  }

  onMount(() => {
    void load();
    return onTopic([`app:${app.id}`, "apps"], () => {
      if (!document.hidden) void load();
    });
  });
</script>

<div id="app-source" class="stack" data-app-pane="source">
  {#if loading && bundle === undefined}
    <LoadingRows label="Loading source files…" />
  {:else if loadError}
    <Card as="section" class="stack justify-items-start">
      <p role="alert" class="text-sm text-destructive">{loadError}</p>
      <Button variant="outline" onclick={load}>Retry loading source</Button>
    </Card>
  {:else if !bundle || !bundle.files.length}
    <Card as="section" class="empty-state">
      <Folder size={22} aria-hidden="true" />
      <h2>No source uploaded yet</h2>
      <p>Deploy from Git or with your agent to inspect this app’s read-only source files here.</p>
    </Card>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-card px-4 py-3 shadow-(--elevation-card)">
      <div class="flex flex-wrap items-center gap-2 text-xs">
        <Badge variant="secondary" class="gap-1.5 font-mono">
          <Layers size={12} aria-hidden="true" />
          rev {bundle.revision.slice(0, 12)}
        </Badge>
        {#if bundle.git_commit}
          <Badge variant="outline" class="gap-1.5 font-mono text-muted-foreground">
            <GitCommitHorizontal size={12} aria-hidden="true" />
            {bundle.git_commit.slice(0, 12)}
          </Badge>
        {/if}
        <span class="tabular-nums text-muted-foreground">{bundle.files.length} {bundle.files.length === 1 ? "file" : "files"}</span>
      </div>
      <span class="text-xs text-muted-foreground">Read-only snapshot</span>
    </div>

    <div class="grid min-w-0 grid-cols-1 gap-3 min-[960px]:grid-cols-[248px_minmax(0,1fr)] min-[960px]:items-start">
      <Card as="section" class="grid gap-2 p-2.5" aria-label="Source files">
        {#if sortedFiles.length > 8}
          <div class="relative">
            <Search size={14} class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted-foreground" aria-hidden="true" />
            <Input
              type="search"
              bind:value={filter}
              placeholder="Filter files…"
              aria-label="Filter source files"
              class="h-8 pl-8 text-xs"
            />
          </div>
        {/if}
        <ul class="thin-scroll grid max-h-[60vh] gap-0.5 overflow-y-auto" role="listbox" aria-label="Files">
          {#each visibleFiles as file (file.path)}
            {@const Icon = iconFor(file.path)}
            {@const active = activeFile?.path === file.path}
            {@const parts = file.path.split("/")}
            {@const base = parts[parts.length - 1]}
            {@const dir = parts.length > 1 ? parts.slice(0, -1).join("/") + "/" : ""}
            <li>
              <button
                type="button"
                role="option"
                aria-selected={active}
                onclick={() => selectedPath = file.path}
                class={[
                  "flex min-h-8 w-full items-center gap-2 rounded-md px-2 py-1.5 text-left font-mono text-xs transition-colors",
                  active
                    ? "bg-primary-soft text-foreground"
                    : "text-muted-foreground hover:bg-accent hover:text-foreground",
                ]}
              >
                <Icon size={14} class={active ? "shrink-0 text-primary" : "shrink-0 text-muted-foreground"} aria-hidden="true" />
                <span class="min-w-0 flex-1 truncate" title={file.path}>
                  {#if dir}<span class="text-muted-foreground/75">{dir}</span>{/if}<span class={active ? "text-foreground" : ""}>{base}</span>
                </span>
              </button>
            </li>
          {:else}
            <li class="px-2 py-4 text-center text-xs text-muted-foreground">No matching files.</li>
          {/each}
        </ul>
      </Card>

      <div class="min-w-0">
        {#if activeFile && decoded}
          {#if decoded.binary}
            <Card as="section" class="empty-state">
              <FileCode size={20} aria-hidden="true" />
              <h3>Binary file</h3>
              <p class="font-mono text-xs">{activeFile.path} · {formatBytes(decoded.bytes)}</p>
            </Card>
          {:else}
            <CodeBlock
              code={decoded.text ?? ""}
              filename={activeFile.path}
              maxHeight="max-h-[68vh]"
            />
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</div>
