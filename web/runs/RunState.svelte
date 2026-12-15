<script lang="ts">
  import Badge from "../ui/badge.svelte";

  let { state }: { state: string } = $props();
  const label = $derived(state.replaceAll("_", " "));
  const problem = $derived(["failed", "uncertain", "Suspended", "Retired version", "Blocked", "Account changed"].includes(label));
  const success = $derived(["completed", "Enabled"].includes(label));
</script>

<Badge variant={label.toLowerCase() === "awaiting approval" ? "warning" : problem ? "secondary" : success ? "success" : "secondary"}
  class={problem ? "bg-destructive-soft text-destructive" : ""}>
  <span class="first-letter:uppercase">{label}</span>
</Badge>
