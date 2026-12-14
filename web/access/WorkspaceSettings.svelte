<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import mark from "../runtap.svg";
  import Logo from "../ui/logo.svelte";
  import { api, errorMessage } from "../api";
  import { session, type Instance } from "../session.svelte";

  let draft = $state<string>();
  const name = $derived(draft ?? session.instance!.name);
  let picker: HTMLInputElement;
  let status = $state("");
  let iconStatus = $state("");
  let saving = $state(false);
  let uploading = $state(false);

  async function reload() {
    session.instance = await api<Instance>("/api/instance");
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    status = "";
    try {
      await api("/api/instance", "PUT", { name });
      await reload();
      draft = undefined;
      status = "Workspace name saved.";
    } catch (error) {
      status = errorMessage(error);
    } finally {
      saving = false;
    }
  }

  async function upload() {
    const file = picker.files?.[0];
    if (uploading || !file) return;
    picker.value = "";
    if (file.size > 2 * 1024 * 1024 || !["image/png", "image/jpeg", "image/webp"].includes(file.type)) {
      iconStatus = "Choose a PNG, JPEG, or WebP image up to 2 MiB.";
      return;
    }
    uploading = true;
    iconStatus = "";
    try {
      const bitmap = await createImageBitmap(file);
      try {
        const canvas = document.createElement("canvas");
        const scale = Math.min(1, 128 / Math.max(bitmap.width, bitmap.height));
        canvas.width = Math.max(1, Math.round(bitmap.width * scale));
        canvas.height = Math.max(1, Math.round(bitmap.height * scale));
        const context = canvas.getContext("2d");
        if (!context) throw new Error("Could not read the selected image.");
        context.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
        const body = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve));
        if (!body) throw new Error("Could not read the selected image.");
        const response = await fetch("/api/instance/icon", { method: "PUT", body });
        if (!response.ok) throw new Error("Could not save this icon.");
      } finally {
        bitmap.close();
      }
      await reload();
      iconStatus = "Icon saved.";
    } catch (error) {
      iconStatus = errorMessage(error);
    } finally {
      uploading = false;
    }
  }

  async function remove() {
    if (uploading) return;
    uploading = true;
    iconStatus = "";
    try {
      await api("/api/instance/icon", "DELETE");
      await reload();
      iconStatus = "Icon removed.";
    } catch (error) {
      iconStatus = errorMessage(error);
    } finally {
      uploading = false;
    }
  }
</script>

<section data-slot="card" class="max-w-xl">
  <form method="post" onsubmit={save}>
    <Label for="workspace-name">Workspace name</Label>
    <div class="flex flex-wrap items-center gap-2">
      <Input id="workspace-name" class="min-w-36 flex-1" placeholder="Runtap" maxlength={96} disabled={saving}
        value={name} oninput={event => { draft = event.currentTarget.value; status = ""; }}/>
      <Button type="submit" disabled={saving || (name.trim() || "Runtap") === session.instance!.name}>Save changes</Button>
    </div>
    <p class="muted">Members and new agent connections see this name. Existing connections keep working.</p>
    <p role="status">{status}</p>
  </form>
  <div class="grid gap-3 border-t pt-4">
    <h2 class="text-sm font-medium">Workspace icon</h2>
    <div class="flex flex-wrap items-center gap-3">
      <Logo class="size-12 rounded-lg border object-contain p-1"
        src={session.instance?.icon_version ? `/api/instance/icon?v=${session.instance.icon_version}` : mark}/>
      <input type="file" aria-label="Upload icon" hidden accept="image/png,image/jpeg,image/webp" bind:this={picker} onchange={upload} />
      <Button variant="outline" disabled={uploading} onclick={() => picker.click()}>
        {session.instance?.icon_version ? "Change icon" : "Upload icon"}
      </Button>
      {#if session.instance?.icon_version}
        <Button variant="ghost" disabled={uploading} onclick={remove}>Remove icon</Button>
      {/if}
    </div>
    <p role="status" class="muted">{uploading ? "Saving…" : iconStatus || "PNG, JPEG or WebP up to 2 MB."}</p>
  </div>
</section>
