<script lang="ts">
  import Badge from "../ui/badge.svelte";

  let { state }: { state: string } = $props();
  const label = $derived(state.replaceAll("_", " "));
  const problem = $derived(["failed", "uncertain", "Suspended", "Retired version", "Blocked", "Account changed"].includes(label));
  const success = $derived(["completed", "Enabled"].includes(label));
</script>

<Badge variant={label.toLowerCase() === "awaiting approval" ? "default" : "secondary"}
  class={problem ? "bg-red-50 text-destructive" : success ? "bg-emerald-50 text-emerald-800" : ""}>
  <span class="first-letter:uppercase">{label}</span>
</Badge>
