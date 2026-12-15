<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import Card from "../ui/card.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPageUrl, errorMessage, RequestError } from "../api";
  import { report } from "../session.svelte";
  import { getNavigation } from "../navigation";
  import type { CatalogEntry } from "../Catalog.svelte";
  import Mark from "../catalog/Mark.svelte";

  let { signal }: { signal: AbortSignal } = $props();
  const navigate = getNavigation();
  const suggestion = api<CatalogEntry[]>("/api/catalog").then(entries => entries.find(entry => entry.onboarding));
  let installing = $state(false);

  async function install(entry: CatalogEntry) {
    const from = location.href;
    installing = true;
    try {
      const app = await api<{ id: string }>("/api/catalog/install", "POST", { entry: entry.id, id: entry.id });
      if (!signal.aborted && from === location.href) location.assign(appPageUrl(app.id));
    } catch (error) {
      if (signal.aborted || from !== location.href) return;
      if (error instanceof RequestError && [404, 409].includes(error.status)) {
        await navigate("/catalog?" + new URLSearchParams({ install: entry.id }));
      } else {
        report(error);
        installing = false;
      }
    }
  }
</script>

{#await suggestion}
  <Card role="status" aria-label="Loading sample app…" class="flex flex-wrap items-center gap-3 shadow-none">
    <span class="size-9 rounded-md bg-muted"></span>
    <div class="grid h-12 flex-[1_1_12rem] content-around max-sm:h-17">
      <span class="h-3 w-1/3 rounded bg-muted"></span>
      <span class="h-2.5 w-2/3 rounded bg-muted"></span>
    </div>
    <span class="h-(--control) w-28 rounded-md bg-muted max-sm:w-full"></span>
  </Card>
{:then starter}
  {#if starter}
    <Card as="section" aria-label="Sample app" class="flex flex-wrap items-center gap-3 shadow-none">
      <Mark entry={starter}/>
      <div class="flex-[1_1_12rem] space-y-1">
        <div class="flex flex-wrap items-center gap-2">
          <h3 class="text-base font-semibold">{starter.title}</h3>
          <Badge variant="secondary">Sample app</Badge>
        </div>
        <p class="text-sm text-muted-foreground">{starter.onboarding}</p>
      </div>
      <Button variant="outline" class="max-sm:w-full" id="install-{starter.id}" disabled={installing} onclick={() => install(starter)}>
        {installing ? "Installing…" : "Install " + starter.title}
      </Button>
    </Card>
  {/if}
{:catch error}
  <p role="alert">{errorMessage(error)}</p>
{/await}
