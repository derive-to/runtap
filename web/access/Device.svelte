<script lang="ts">
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { tick } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { session } from "../session.svelte";

  let code = $state("");
  let review = $state<{ code: string; apps: string[] }>();
  let scope = $state("selected");
  let workflows = $state(false);
  let approval = $state("browser");
  let selected = $state<string[]>([]);
  let pending = $state(false);
  let status = $state("");
  let scopePicker = $state<HTMLSelectElement>();
  let codeInput = $state<HTMLInputElement>();

  async function check(event: SubmitEvent) {
    event.preventDefault();
    if (pending || review) return;
    pending = true;
    status = "";
    try {
      const current = code;
      const { apps } = await api<{ apps: string[] }>("/api/cli/device/review", "POST", { code: current });
      workflows = false;
      review = { code: current, apps };
      selected = [];
      scope = apps.length ? "selected" : "all";
      await tick();
      scopePicker?.focus();
    } catch (error) {
      status = error instanceof RequestError && error.status === 404
        ? "That code is unavailable. Check your terminal and try again." : errorMessage(error);
    } finally {
      pending = false;
    }
  }

  async function changeCode() {
    if (pending) return;
    review = undefined;
    code = "";
    status = "";
    await tick();
    codeInput?.focus();
  }

  async function decide(allow: boolean) {
    if (!review || pending) return;
    if (allow && scope === "selected" && !selected.length) {
      status = "Select at least one app or choose all apps.";
      return;
    }
    pending = true;
    try {
      await api("/api/cli/device/decision", "POST", {
        code: review.code,
        scope: allow ? {
          apps: scope === "all" ? { type: "all" } : { type: "selected", apps: selected },
          approval_mode: approval,
          workflows: scope === "all" && workflows,
        } : null,
      });
      code = "";
      status = allow ? "Device connected. Return to your terminal." : "Request denied.";
    } catch (error) {
      status = error instanceof RequestError && error.status === 404
        ? "That code expired. Start a new sign-in from your terminal." : errorMessage(error);
    } finally {
      review = undefined;
      pending = false;
    }
  }
</script>

{#if session.instance?.hosted}
  <section id="device-login" class="stack">
    <form id="device-enter-code" data-slot="card" method="post" onsubmit={check}>
      <Label for="device-code">Code from your terminal</Label>
      <Input id="device-code" type="text" autocomplete="off" spellcheck={false} maxlength={16} required readonly={pending || Boolean(review)} bind:value={code} bind:ref={codeInput} />
      <Button type="submit" id="check-device-code" disabled={pending || Boolean(review)}>Review access</Button>
    </form>
    {#if review}
      <form id="device-review" data-slot="card" method="post" onsubmit={event => { event.preventDefault(); void decide(true); }}>
        <p>Review access for code <code id="reviewed-device-code">{review.code}</code>.</p>
        <Label for="device-app-scope">App access</Label>
        <NativeSelect id="device-app-scope" bind:value={scope} bind:ref={scopePicker}>
          <option value="selected">Selected apps</option>
          <option value="all">All apps I can access</option>
        </NativeSelect>
        <div id="device-apps" hidden={scope === "all"}>
          {#each review.apps as app (app)}
            <Label><Checkbox value={app} bind:group={selected} />{app}</Label>
          {/each}
        </div>
        {#if scope === "all"}
          <Label><Checkbox bind:checked={workflows} /> Create workflows and read runs across apps</Label>
          <p>Scheduled work continues after this device disconnects. Stop it in Runs.</p>
        {/if}
        <Label for="device-approval-mode">Where to review tool approvals</Label>
        <NativeSelect id="device-approval-mode" bind:value={approval}>
          <option value="browser">In this browser</option>
          <option value="terminal">In the terminal</option>
        </NativeSelect>
        <div class="actions">
          <Button type="submit" id="approve-device" disabled={pending}>Connect device</Button>
          <Button variant="outline" id="deny-device" type="button" disabled={pending} onclick={() => decide(false)}>Deny</Button>
          <Button variant="outline" type="button" disabled={pending} onclick={changeCode}>Change code</Button>
        </div>
      </form>
    {/if}
    <p id="device-status" role="status">{status}</p>
  </section>
{/if}
