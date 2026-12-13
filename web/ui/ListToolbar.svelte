<script lang="ts">
  import { RefreshCw, Search } from "@lucide/svelte";
  import type { Snippet } from "svelte";
  import Input from "./input.svelte";
  import Button from "./button.svelte";

  let { label, placeholder, value = $bindable(), busy, refresh, refreshLabel, children, oninput, id }: {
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
  let field = $state<HTMLInputElement>();
  export function focus() { field?.focus(); }
</script>

<div class="toolbar">
  <label class="relative">
    <Search aria-hidden="true" size={16} class="absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground" />
    <Input type="search" class="mt-0 pl-9" aria-label={label} {placeholder} bind:value bind:ref={field} {oninput}/>
  </label>
  {@render children()}
  <Button {id} variant="outline" size="icon" aria-label={refreshLabel} title={refreshLabel} disabled={busy} onclick={refresh}>
    <RefreshCw size={16} class={busy ? "motion-safe:animate-spin" : ""}/>
  </Button>
</div>

<style>
  .toolbar {display:grid; grid-template-columns:minmax(0,1fr) minmax(12rem,23%) auto; gap:10px; align-items:center}
  @media(max-width:600px) {
    .toolbar {grid-template-columns:minmax(0,1fr) auto; gap:8px}
    label {grid-column:1 / -1}
  }
</style>
