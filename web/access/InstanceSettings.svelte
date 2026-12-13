<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import { api, errorMessage } from "../api";
  import { session, type Instance } from "../session.svelte";

  let name = $state(session.instance!.name);
  let slug = $state(session.instance!.slug);
  let status = $state("");
  let iconStatus = $state("");
  let saving = $state(false);
  let uploading = $state(false);

  async function reload() {
    const updated = await api<Instance>("/api/instance");
    session.instance = updated;
    return updated;
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    status = "";
    try {
      await api("/api/instance", "PUT", { name, slug });
      ({ name, slug } = await reload());
      status = "Instance settings saved.";
    } catch (error) {
      status = errorMessage(error);
    } finally {
      saving = false;
    }
  }

  async function upload(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    if (uploading) return;
    const form = event.currentTarget;
    const file = new FormData(form).get("icon");
    if (!(file instanceof File) || file.size > 2 * 1024 * 1024 || !["image/png", "image/jpeg", "image/webp"].includes(file.type)) {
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
      form.reset();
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

<form id="instance-settings" data-slot="card" method="post" onsubmit={save}>
  <h2>Instance settings</h2>
  <Label for="instance-label">Instance name</Label>
  <Input id="instance-label" maxlength={120} required bind:value={name} />
  <Label for="instance-slug">URL slug</Label>
  <Input id="instance-slug" maxlength={45} required bind:value={slug} />
  <a id="instance-url" href={`/instance/${session.instance!.slug}`}>{new URL(`/instance/${session.instance!.slug}`, location.origin).href}</a>
  <Button variant="outline" type="submit" disabled={saving}>Save instance</Button>
  <p id="instance-status" role="status">{status}</p>
</form>
<form id="instance-icon-settings" data-slot="card" method="post" onsubmit={upload}>
  <h2>Instance icon</h2>
  <Label for="instance-image">Upload icon</Label>
  <Input id="instance-image" name="icon" type="file" accept="image/png,image/jpeg,image/webp" />
  <div class="actions">
    <Button variant="outline" type="submit" disabled={uploading}>Save icon</Button>
    {#if session.instance?.icon_version}
      <Button variant="outline" id="remove-instance-icon" type="button" disabled={uploading} onclick={remove}>Remove icon</Button>
    {/if}
  </div>
  <p id="instance-icon-status" role="status">{iconStatus}</p>
</form>
