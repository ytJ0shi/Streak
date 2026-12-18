<script lang="ts">
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import Icon from "./lib/Icon.svelte";
  // Plain browser (dev mock): no Tauri window; buttons become no-ops.
  const w = "__TAURI_INTERNALS__" in window ? getCurrentWindow() : ({ minimize() {}, toggleMaximize() {}, close() {} } as ReturnType<typeof getCurrentWindow>);
</script>
<div class="tb" data-tauri-drag-region>
  <div class="tb-l" data-tauri-drag-region><img src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'%3E%3Cdefs%3E%3ClinearGradient id='g' x1='0' x2='1'%3E%3Cstop offset='0' stop-color='%233DE3FF'/%3E%3Cstop offset='.5' stop-color='%237C6CFF'/%3E%3Cstop offset='1' stop-color='%23FF4FD0'/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect x='3' y='3' width='18' height='18' rx='5' fill='url(%23g)'/%3E%3C/svg%3E" width="16" height="16" alt="" data-tauri-drag-region /><span data-tauri-drag-region>Streak</span></div>
  <div class="wc">
    <button aria-label="Minimize" onclick={() => w.minimize()}><Icon n="minus" size={14} /></button>
    <button aria-label="Maximize" onclick={() => w.toggleMaximize()}><Icon n="square" size={13} /></button>
    <button class="x" aria-label="Close" onclick={() => w.close()}><Icon n="close" size={14} /></button>
  </div>
</div>
