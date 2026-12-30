<script lang="ts">
  import Icon from "./Icon.svelte";

  // Escape is handled by the page, which owns the open state.
  let { names, oncancel, onconfirm }: { names: string[]; oncancel: () => void; onconfirm: () => void } = $props();
  // `autofocus` does nothing here: the button that opened the dialog still has the focus.
  const focus = (el: HTMLElement) => el.focus();
</script>

<div class="scrim" role="presentation" onclick={oncancel}>
  <div class="glass strong dlg" role="dialog" aria-modal="true" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <h2 class="h2">Delete {names.length > 1 ? `${names.length} clips` : "this clip"}?</h2>
    <div class="sub" style="margin:6px 0 16px;word-break:break-all">{names.length > 1 ? `${names.length} clips move` : `${names[0]} moves`} to the Recycle Bin.</div>
    <div class="row" style="gap:8px;justify-content:flex-end">
      <button class="btn" onclick={oncancel}>Cancel</button>
      <button class="btn danger" use:focus onclick={onconfirm}><Icon n="trash" size={15} />Delete</button>
    </div>
  </div>
</div>

<style>
  .scrim { position: fixed; inset: 0; z-index: 60; display: grid; place-items: center; background: rgba(5, 6, 12, 0.55); }
  .dlg { width: 360px; padding: 18px 20px; border-radius: 16px; }
</style>
