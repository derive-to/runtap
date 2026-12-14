<script lang="ts">
  import { untrack } from "svelte";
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

  let { name, path, review }: {
    name: string; path: string;
    review?: { app: string; accounts: string[]; saved: () => Promise<void> };
  } = $props();
  let expanded = $state(untrack(() => !!review));
  let settings = $state<Settings>();
  const choices = $derived(settings?.choices.filter(choice =>
    !review || (choice.app === review.app && review.accounts.includes(choice.account)
      && !settings?.policy.accounts?.some(saved => key(saved) === key(choice)))) ?? []);
  const display = $derived(accountNames(choices.map(({ label, account }) => ({ label, id: account }))));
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
      const saved = loaded.policy.accounts?.map(key) ?? [];
      selected = review ? [] : saved;
      missing = saved.some(id => !loaded.choices.some(choice => key(choice) === id));
      status = "";
    } catch (error) {
      if (current === generation) status = errorMessage(error);
    }
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!settings || pending || (review && (mode !== "selected" || !selected.length))) return;
    pending = true;
    status = "Saving account access…";
    try {
      const accounts = choices.filter(choice => selected.includes(key(choice))).map(({ app, account }) => ({ app, account }));
      let current = settings;
      if (review) {
        const app = review.app;
        const forApp = (s: Settings) => JSON.stringify([
          s.policy.mode, s.policy.accounts?.filter(a => a.app === app), s.choices.filter(a => a.app === app),
        ]);
        current = await api<Settings>(path);
        if (forApp(current) !== forApp(settings)) {
          status = "Account access changed. Reopen this section to review it.";
          return;
        }
        accounts.push(...current.policy.accounts ?? []);
      }
      const policy = mode === "linked" ? { mode } : { mode, accounts };
      const { revision } = await api<{ revision: string }>(path, "PUT", { revision: current.revision, policy });
      settings.revision = revision;
      missing = false;
      status = "Personal account access saved.";
      await review?.saved();
    } catch (error) {
      status = errorMessage(error);
    } finally {
      pending = false;
    }
  }
</script>

<details class="connection-account-policy" bind:open={expanded} ontoggle={toggle}>
  <summary aria-label={`Personal accounts for ${name}`}>Personal accounts</summary>
  {#if settings && review && (mode !== "selected" || missing || !choices.length)}
    <p>Account access changed. Check the connection before continuing.</p>
  {:else if settings}
    <form method="post" onsubmit={save} onchange={() => status = ""}>
      {#if !review}
        <Label>
          Personal account access
          <NativeSelect aria-label="Personal account access" bind:value={mode} disabled={pending}>
            <option value="linked">Use app defaults</option><option value="selected">Choose personal accounts</option>
          </NativeSelect>
        </Label>
      {/if}
      <fieldset hidden={mode === "linked"} disabled={pending}>
        {#if !review}
          <legend>Linked personal accounts</legend>
          <p>Save with all accounts unchecked to block personal account access.</p>
        {/if}
        {#each choices as choice (key(choice))}
          <Label><Checkbox value={key(choice)} bind:group={selected} />{choice.app} · {display({ label: choice.label, id: choice.account })} · {choice.slots}</Label>
        {/each}
        {#if missing}<p>Some saved accounts are unavailable. Saving uses the checked accounts.</p>{/if}
        {#if !settings.choices.length}<p>Link a personal account in an app to add it here.</p>{/if}
      </fieldset>
      <Button variant={review ? "default" : "outline"} type="submit" disabled={pending || (!!review && !selected.length)}>Save account access</Button>
    </form>
  {/if}
  <p role="status">{status}</p>
</details>
