<script lang="ts">
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { appPath } from "../api";
  import type { App, Failure, Slot } from "./model";
  import AccountSlot from "./AccountSlot.svelte";
  import Sharing from "./Sharing.svelte";

  let { app, accounts, onError }: { app: App; accounts: Record<string, Slot>; onError: Failure } = $props();
  let selected = $state("");
  let locked = $state(false);
  const slots = $derived(Object.entries(accounts).filter(([, slot]) => slot.scope === "personal" || app.editable));
  const slot = $derived(slots.find(([name]) => name === selected) ?? slots[0]);
</script>

<div class="card-stack" data-app-pane="access">
  {#if slot}
    {#key JSON.stringify([slot[0], app.active?.digest])}
      <AccountSlot version={app.active!.digest} path={appPath(app.id) + "/accounts/" + encodeURIComponent(slot[0])}
        name={slot[0]} definition={slot[1]} bind:locked {onError}>
        {#if slots.length > 1}
          <Label for="slot-name">Slot</Label>
          <NativeSelect id="slot-name" required value={slot[0]} disabled={locked} onchange={event => selected = event.currentTarget.value}>
            {#each slots as [name, definition] (name)}<option value={name}>{name} ({definition.scope})</option>{/each}
          </NativeSelect>
        {/if}
      </AccountSlot>
    {/key}
  {/if}
  {#if app.owned}<Sharing path={appPath(app.id)} {onError} />{/if}
</div>
