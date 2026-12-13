<script lang="ts">
  import Card from "../ui/card.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, tick } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import ToolInput from "./ToolInput.svelte";

  type Prompt = { id: string; form: { message: string; requestedSchema: unknown } };
  let { id, paused = false }: { id: string; paused?: boolean } = $props();
  let current = $state<Prompt>();
  let heading = $state<HTMLHeadingElement>();
  let input = $state<ToolInput>();
  let answering = $state(false);
  let unavailable = $derived(paused || answering);
  let status = $state("");
  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());
  let seen: string | undefined;

  $effect(() => {
    if (paused) return;
    const path = "/api/mcp/forms/" + encodeURIComponent(id);
    const controller = new AbortController();
    const { signal } = controller;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const { prompt } = await api<{ prompt?: Prompt }>(path, "GET", undefined, signal);
        if (!signal.aborted && prompt && prompt.id !== seen) {
          seen = prompt.id;
          status = "";
          current = prompt;
          await tick();
          heading?.focus();
        }
      } catch {
        if (signal.aborted) return;
      }
      if (!signal.aborted) timer = setTimeout(poll, 250);
    }
    void poll();
    return () => { controller.abort(); clearTimeout(timer); };
  });

  async function answer(action: "accept" | "decline" | "cancel") {
    const prompt = current;
    const { signal } = lifetime;
    if (!prompt || signal.aborted || unavailable) return;
    try {
      const content = action === "accept" ? input?.read() : undefined;
      if (action === "accept" && !content) return;
      answering = true;
      status = "";
      await api("/api/mcp/forms/" + encodeURIComponent(id), "POST", {
        prompt_id: prompt.id, response: { action, ...(content && { content: content.value }) },
      }, signal);
      if (!signal.aborted && current?.id === prompt.id) current = undefined;
    } catch (error) {
      if (!signal.aborted) status = error instanceof RequestError && error.status === 422
        ? "Some values do not match the form." : errorMessage(error);
    } finally {
      if (!signal.aborted) answering = false;
    }
  }
</script>

{#if current}
  <Card as="section" id="tool-input-request"  aria-label="Tool input request" data-form-session={id}>
    <form onsubmit={event => { event.preventDefault(); void answer("accept"); }}>
      <h3 tabindex="-1" bind:this={heading}>Tool needs input</h3>
      <p>{current.form.message}</p>
      {#key current.id}
        <ToolInput schema={current.form.requestedSchema} disabled={answering} bind:this={input} />
      {/key}
      <div class="actions">
        <Button type="submit" disabled={unavailable}>Continue</Button>
        <Button variant="outline" type="button" disabled={unavailable} onclick={() => answer("decline")}>Decline input</Button>
        <Button variant="outline" type="button" disabled={unavailable} onclick={() => answer("cancel")}>Cancel input</Button>
      </div>
      <p role="status">{paused ? "Check run status before answering." : status}</p>
    </form>
  </Card>
{/if}
