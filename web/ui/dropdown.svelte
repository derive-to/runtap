<script lang="ts">
  import type { Snippet } from "svelte";
  import { Ellipsis } from "@lucide/svelte";
  import Button from "./button.svelte";
  import { cn } from "./utils";

  let {
    open = $bindable(false),
    label,
    align = "end",
    class: className,
    menuClass,
    trigger,
    children,
  }: {
    open?: boolean;
    label: string;
    align?: "start" | "end";
    class?: string;
    menuClass?: string;
    trigger?: Snippet<[{ open: boolean; toggle: () => void }]>;
    children: Snippet<[{ close: () => void }]>;
  } = $props();

  let container = $state<HTMLDivElement>();
  let triggerRef = $state<HTMLElement>();

  function toggle() {
    open = !open;
  }

  function close(restoreFocus = false) {
    if (!open) return;
    open = false;
    if (restoreFocus) triggerRef?.focus();
  }

  function onOutside(event: Event) {
    if (!open || !container) return;
    if (!event.composedPath().includes(container)) close(false);
  }

  function onKeydown(event: KeyboardEvent) {
    if (!open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close(true);
    }
  }
</script>

<svelte:window onpointerdown={onOutside} onfocusin={onOutside} onkeydown={onKeydown} />

<div bind:this={container} class={cn("relative inline-flex", className)}>
  {#if trigger}
    {@render trigger({ open, toggle })}
  {:else}
    <Button
      bind:ref={triggerRef}
      type="button"
      size="icon"
      variant="ghost"
      aria-label={label}
      title={label}
      aria-haspopup="menu"
      aria-expanded={open}
      class="text-muted-foreground hover:text-foreground"
      onclick={toggle}
    >
      <Ellipsis size={16} aria-hidden="true" />
    </Button>
  {/if}
  {#if open}
    <div
      role="menu"
      aria-label={label}
      class={cn(
        "absolute top-full z-(--z-dropdown) mt-1.5 min-w-48 rounded-xl bg-card p-1.5 text-card-foreground shadow-(--elevation-popover)",
        align === "end" ? "right-0" : "left-0",
        menuClass,
      )}
    >
      {@render children({ close: () => close(false) })}
    </div>
  {/if}
</div>
