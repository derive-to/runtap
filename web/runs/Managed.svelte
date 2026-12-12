<script lang="ts">
  import { api } from "../api";
  import type { Manifest } from "../apps/model";
  import ToolInput from "../apps/ToolInput.svelte";
  import { panel } from "./panel.svelte";

  let {path,manifest,shared}: {path:string; manifest:Manifest; shared:boolean} = $props();
  type Hook = {id:string; name:string; status:string; callback:string};
  type Setup = {setup:{instructions:string; signingSecret:string}; callback:string; secret:string; state_schema:unknown};
  const labels:Record<string,string> = {
    pending:"Pending", registering:"Registering", register_failed:"Registration failed",
    setup_required:"Setup required", active:"Webhook ready", removing:"Removing",
    remove_failed:"Removal failed", removal_required:"Confirm provider removal",
  };
  const definitions = $derived(Object.entries(manifest.webhooks ?? {}).filter(([,h]) => shared || manifest.accounts[h.account]?.scope==="personal"));
  const hooks = panel(() => api<Hook[]>(path), list => list.some(h => ["registering","removing"].includes(h.status)) ? 1000 : undefined);
  const endpoint = (id:string) => path+"/"+encodeURIComponent(id);
  let name = $state("");
  const choice = $derived(definitions.find(([id]) => id === name) ?? definitions[0]);
  let config = $state<ToolInput>();
  let fields = $state<ToolInput>();
  let detail = $state<{url:string; removing:boolean; data:Setup}>();
  let show = $state(false);

  function save(event:SubmitEvent) {
    event.preventDefault();
    void hooks.change(async () => {
      const input = config?.read();
      if (input) await api(path,"POST",{name:choice[0],config:input.value});
    });
  }
  function setup(hook:Hook) {
    void hooks.change(async () => {
      const url = endpoint(hook.id)+"/setup";
      show = false;
      detail = {url,removing:hook.status==="removal_required",data:await api<Setup>(url)};
    });
  }
  function finish(event:SubmitEvent & {currentTarget:HTMLFormElement}) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    void hooks.change(async () => {
      if (!detail) return;
      const {url,removing} = detail;
      const state = removing ? undefined : fields?.read();
      if (!removing && !state) return;
      await api(url,"POST",{
        action:removing ? "removed" : "finish", confirmed:form.has("confirmed"),
        state:state?.value, secret:form.get("secret") ?? undefined,
      });
      detail = undefined;
    });
  }
</script>

{#if choice || hooks.data?.length || hooks.status}
  <section id="managed-webhooks" class="panel stack" aria-label="Provider webhooks">
    <h3>Provider webhooks</h3>
    {#if choice}
      <form onsubmit={save}>
        <div><label for="managed-webhook-definition">Webhook</label><select id="managed-webhook-definition" value={choice[0]} onchange={e => name=e.currentTarget.value}>
          {#each definitions as [id]}<option>{id}</option>{/each}
        </select></div>
        <p>Account slot: {choice[1].account}</p>
        {#key choice[0]}<ToolInput schema={choice[1].config} bind:this={config}/>{/key}
        <button disabled={hooks.busy}>Save webhook configuration</button>
      </form>
    {/if}
    <ul class="record-list">
      {#each hooks.data ?? [] as hook (hook.id)}
        <li>{hook.name} · {labels[hook.status] ?? hook.status} <code>{hook.callback}</code>
          <div class="actions">
            {#if ["setup_required","removal_required"].includes(hook.status)}
              <button disabled={hooks.busy} onclick={() => setup(hook)}>{hook.status==="setup_required" ? "Complete setup" : "Finish removal"}</button>
            {/if}
            {#if ["pending","register_failed","remove_failed"].includes(hook.status)}
              <button disabled={hooks.busy} onclick={() => hooks.change(() => api(endpoint(hook.id)+"/retry","POST",{}))}>Retry webhook</button>
            {/if}
            {#if !["removal_required","removing"].includes(hook.status)}
              <button disabled={hooks.busy} onclick={() => hooks.change(async () => {await api(endpoint(hook.id),"DELETE"); detail=undefined})}>Remove webhook</button>
            {/if}
          </div>
        </li>
      {:else}<li>No configured webhooks.</li>{/each}
    </ul>
    <button onclick={hooks.load}>Refresh webhooks</button>
    {#if detail}
      {#key detail}
        {@const {data,removing} = detail}
        <form onsubmit={finish}>
          <h4>{removing ? "Finish removal" : "Complete setup"}</h4>
          <p>{data.setup.instructions}</p>
          <p>Callback URL</p><code>{data.callback}</code>
          {#if !removing}
            {#if data.setup.signingSecret === "provider"}
              <label>Provider signing secret<input name="secret" type="password" autocomplete="off" required></label>
            {:else}
              <label>Signing secret<input readonly type={show ? "text" : "password"} value={data.secret} autocomplete="off"></label>
              <button type="button" onclick={() => show=!show}>Show or hide signing secret</button>
            {/if}
            <ToolInput schema={data.state_schema} bind:this={fields}/>
          {/if}
          <label><input type="checkbox" name="confirmed" required>{removing ? "I removed this webhook in the provider." : "I added this webhook in the provider."}</label>
          <button disabled={hooks.busy}>{removing ? "Confirm removal" : "Finish setup"}</button>
          <button type="button" onclick={() => detail=undefined}>Close setup</button>
        </form>
      {/key}
    {/if}
    <p role="status">{hooks.status}</p>
  </section>
{/if}
