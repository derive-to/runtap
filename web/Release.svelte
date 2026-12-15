<script lang="ts">
  import Dialog from "./ui/dialog.svelte";
  import { CircleArrowUp } from "@lucide/svelte";
  import Button from "./ui/button.svelte";
  import { api } from "./api";
  type Release = { current: string; available: string; notes?: string };
  const release = api<{update?: Release}>("/api/self-host/update").then(r => r.update).catch(() => undefined);
  let dialog = $state<HTMLDialogElement>();
</script>

{#await release then update}
  {#if update}
    <aside id="release-notice">
      <Button variant="outline" id="open-release-notice" title={`How to update to v${update.available}`} onclick={() => dialog?.showModal()}><CircleArrowUp/><span>How to update to v{update.available}</span></Button>
    </aside>
    <Dialog id="release-dialog" bind:ref={dialog} aria-labelledby="release-dialog-title">
      <h2 id="release-dialog-title">How to update Runtap</h2>
      <p id="release-versions">You’re running Runtap v{update.current}. Your release feed lists v{update.available}.</p>
      <ol>
        <li>From the current release directory, run <code>sudo ./runtap-host backup /absolute/path/to/backup.tgz</code>. Protect the archive because it contains the vault key.</li>
        <li>Extract the new release into a separate directory. From there, run <code>sudo ./runtap-host upgrade</code> with the same deployment settings.</li>
        <li>Run <code>sudo ./runtap-host status</code>, check <code>/health</code> and sign in. Keep the previous release with its backup for recovery.</li>
      </ol>
      {#if update.notes}<a id="release-notes" target="_blank" rel="noopener noreferrer" href={update.notes}>Release notes</a>{/if}
      <form method="dialog"><Button variant="outline" type="submit">Close</Button></form>
    </Dialog>
  {/if}
{/await}
