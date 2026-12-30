<script lang="ts">
  import NotesView from "./NotesView.svelte";
  import { whatsNew, history, closeWhatsNew } from "./releaseNotes.svelte";

  /** `home`: the library is showing. The automatic dialog never covers another page. */
  let { home }: { home: boolean } = $props();
  const list = $derived(
    whatsNew.reopened ? history : whatsNew.ready && home ? whatsNew.unseen : [],
  );

  // `autofocus` does nothing here (see FolderDialog).
  const focus = (el: HTMLElement) => el.focus();

  // The capture phase keeps every key away from the shortcuts of the page behind.
  function modal(dlg: HTMLElement) {
    const onKey = (e: KeyboardEvent) => {
      e.stopPropagation();
      if (e.key === "Escape") {
        e.preventDefault();
        closeWhatsNew();
      } else if (e.key === "Tab") {
        e.preventDefault();
        const stops = Array.from(dlg.querySelectorAll<HTMLElement>("[tabindex='0'], button"));
        const i = stops.indexOf(document.activeElement as HTMLElement);
        stops[(i + (e.shiftKey ? -1 : 1) + stops.length) % stops.length]?.focus();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return { destroy: () => window.removeEventListener("keydown", onKey, true) };
  }
</script>

{#if list.length}
  <div class="scrim" role="presentation" onclick={closeWhatsNew}>
    <div class="glass strong dlg" role="dialog" aria-modal="true" aria-labelledby="whats-new-title" tabindex="-1" use:modal onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <h2 class="h2" id="whats-new-title">What's new in Streak {__APP_VERSION__}</h2>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="body" tabindex="0">
        {#each list as s (s.version)}
          <NotesView text={list.length > 1 ? s.text : s.text.replace(/^## .*\n+/, "")} />
        {/each}
      </div>
      <div class="row" style="justify-content:flex-end;margin-top:14px">
        <button class="btn primary" use:focus onclick={closeWhatsNew}>Got it</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .scrim { position: fixed; inset: 0; z-index: 70; display: grid; place-items: center; background: rgba(5, 6, 12, 0.55); }
  .dlg { display: flex; flex-direction: column; width: min(480px, calc(100vw - 40px)); max-height: calc(100vh - 80px); padding: 18px 20px; border-radius: 16px; }
  .body { display: flex; flex-direction: column; gap: 14px; min-height: 0; overflow-y: auto; margin-top: 12px; padding-right: 6px; }
  .body > :global(*) { flex: none; }
</style>
