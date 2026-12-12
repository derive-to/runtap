<script lang="ts">
  import { api } from "./api";
  type Release = { current: string; available: string; notes?: string };
  const release = api<{update?: Release}>("/api/self-host/update").then(r => r.update).catch(() => undefined);
  let dialog: HTMLDialogElement;
</script>

{#await release then update}
  {#if update}
    <aside id="release-notice">
      <button id="open-release-notice" onclick={() => dialog.showModal()}>How to update to v{update.available}</button>
    </aside>
    <dialog id="release-dialog" bind:this={dialog} aria-labelledby="release-dialog-title">
      <h2 id="release-dialog-title">How to update Runtap</h2>
      <p id="release-versions">This instance runs v{update.current}. Your release feed lists v{update.available}.</p>
      <ol>
        <li>Stop Runtap and back up the persistent data directory. Keep an encrypted copy of the vault key.</li>
        <li>Pull or build the new release image and set <code>RUNTAP_IMAGE</code> to its tag or digest.</li>
        <li>Recreate Runtap with the same Compose settings and data directory. Check <code>/health</code> and sign in.</li>
      </ol>
      {#if update.notes}<a id="release-notes" target="_blank" rel="noopener noreferrer" href={update.notes}>Release notes</a>{/if}
      <form method="dialog"><button>Close</button></form>
    </dialog>
  {/if}
{/await}
