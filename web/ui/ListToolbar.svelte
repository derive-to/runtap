<script lang="ts">
  import Label from "./label.svelte";
  import { RefreshCw, Search } from "@lucide/svelte";
  import type { Snippet } from "svelte";
  import Input from "./input.svelte";
  import Button from "./button.svelte";

  let { emptyTitle, label, placeholder, value = $bindable(), busy, refresh, refreshLabel, children, oninput, id }: {
    emptyTitle?: string;
    label: string;
    placeholder: string;
    value: string;
    busy: boolean;
    refresh: () => void;
    refreshLabel: string;
    children: Snippet;
    oninput?: () => void;
    id?: string;
  } = $props();
  let filtering = $state(false);
  const showTitle = $derived(emptyTitle && !filtering);
  let field = $state<HTMLInputElement>();
  export function focus() { field?.focus(); }
</script>

<div
  onfocusin={() => { if (!emptyTitle) filtering = true; }}
  onfocusout={event => {
    if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) filtering = false;
  }}
  class={showTitle ? "flex items-center justify-between gap-2" : "grid grid-cols-[minmax(0,1fr)_auto] items-center gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(12rem,23%)_auto] [&>[data-slot=native-select-wrapper]]:flex"}>
  {#if showTitle}
    <h2 class="text-base">{emptyTitle}</h2>
  {:else}
    <Label class="relative max-sm:col-span-full">
      <Search aria-hidden="true" size={16} class="absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground" />
      <Input type="search" class="mt-0 pl-9" aria-label={label} {placeholder} bind:value bind:ref={field} {oninput}/>
    </Label>
    {@render children()}
  {/if}
  <Button {id} variant="outline" size="icon" aria-label={refreshLabel} title={refreshLabel} aria-disabled={busy} onclick={() => { if (!busy) refresh(); }}>
    <RefreshCw size={16} class={busy ? "motion-safe:animate-spin" : ""}/>
  </Button>
</div>
