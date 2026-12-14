<script lang="ts">
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { accountNames } from "../apps/account";
  import { api, errorMessage } from "../api";

  type Account = { app: string; account: string };
  type Settings = {
    policy: { mode: "linked" | "selected"; accounts?: Account[] };
    choices: (Account & { label: string; slots: string })[];
    revision: string;
  };

  let { name, path }: { name: string; path: string } = $props();
  let settings = $state<Settings>();
  const display = $derived(accountNames(settings?.choices.map(({ label, account }) => ({ label, id: account })) ?? []));
  let status = $state("");
  let mode = $state("linked");
  let selected = $state<string[]>([]);
  let pending = $state(false);
  let generation = 0;
  let missing = $state(false);
  const key = ({ app, account }: Account) => JSON.stringify([app, account]);

  async function toggle(event: ToggleEvent & { currentTarget: HTMLDetailsElement }) {
    if (pending) return;
    const current = ++generation;
    if (!event.currentTarget.open) return;
    settings = undefined;
    status = "Loading account access…";
    try {
      const loaded = await api<Settings>(path);
      if (current !== generation) return;
      settings = loaded;
      mode = loaded.policy.mode;
      selected = loaded.policy.accounts?.map(key) ?? [];
      missing = selected.some(saved => !loaded.choices.some(choice => key(choice) === saved));
      status = "";
    } catch (error) {
      if (current === generation) status = errorMessage(error);
    }
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!settings || pending) return;
    pending = true;
    status = "Saving account access…";
    const policy = mode === "linked" ? { mode } : {
      mode,
      accounts: settings.choices.filter(choice => selected.includes(key(choice))).map(({ app, account }) => ({ app, account })),
    };
    try {
      const { revision } = await api<{ revision: string }>(path, "PUT", { revision: settings.revision, policy });
      settings.revision = revision;
      missing = false;
      status = "Personal account access saved.";
    } catch (error) {
      status = errorMessage(error);
    } finally {
      pending = false;
    }
  }
</script>

<details class="connection-account-policy" ontoggle={toggle}>
  <summary aria-label={`Personal accounts for ${name}`}>Personal accounts</summary>
  {#if settings}
    <form method="post" onsubmit={save} onchange={() => status = ""}>
      <Label>
        Personal account access
        <NativeSelect aria-label="Personal account access" bind:value={mode} disabled={pending}>
          <option value="linked">Use linked personal accounts</option><option value="selected">Choose personal accounts</option>
        </NativeSelect>
      </Label>
      <fieldset hidden={mode === "linked"} disabled={pending}>
        <legend>Linked personal accounts</legend>
        <p>Save with all accounts unchecked to block personal account access.</p>
        {#each settings.choices as choice (key(choice))}
          <Label><Checkbox value={key(choice)} bind:group={selected} />{choice.app} · {display({ label: choice.label, id: choice.account })} · {choice.slots}</Label>
        {/each}
        {#if missing}<p>Some saved accounts are unavailable. Saving uses the checked accounts.</p>{/if}
        {#if !settings.choices.length}<p>Link a personal account in an app to add it here.</p>{/if}
      </fieldset>
      <Button variant="outline" type="submit" disabled={pending}>Save account access</Button>
    </form>
  {/if}
  <p role="status">{status}</p>
</details>
