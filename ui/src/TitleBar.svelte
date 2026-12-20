<script lang="ts">
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import Icon from "./lib/Icon.svelte";
  // Plain browser (dev mock): no Tauri window; buttons become no-ops.
  const w = "__TAURI_INTERNALS__" in window ? getCurrentWindow() : ({ minimize() {}, toggleMaximize() {}, close() {} } as ReturnType<typeof getCurrentWindow>);
</script>
<div class="tb" data-tauri-drag-region>
  <div class="tb-l" data-tauri-drag-region><img src="data:image/svg+xml,%3Csvg width=%2732%27 height=%2732%27 viewBox=%270 0 32 32%27 xmlns=%27http://www.w3.org/2000/svg%27 role=%27img%27 aria-label=%27Streak%27%3E%3Cdefs%3E%3ClinearGradient id=%27g118%27 x1=%270%27 y1=%270%27 x2=%270%27 y2=%271%27%3E%3Cstop offset=%270%27 stop-color=%27%23262a40%27/%3E%3Cstop offset=%271%27 stop-color=%27%230d0e17%27/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect x=%271%27 y=%271%27 width=%2730%27 height=%2730%27 rx=%278%27 fill=%27url(%23g118)%27/%3E%3Crect x=%271.5%27 y=%271.5%27 width=%2729%27 height=%2729%27 rx=%277.5%27 fill=%27none%27 stroke=%27%23fff%27 stroke-opacity=%27.28%27/%3E%3Cdefs%3E%3ClinearGradient id=%27g119%27 x1=%270%27 y1=%271%27 x2=%271%27 y2=%270%27%3E%3Cstop offset=%270%27 style=%27stop-color:%23FF4FD0%3Bstop-opacity:.0%27/%3E%3Cstop offset=%27.45%27 style=%27stop-color:%237C6CFF%3Bstop-opacity:.85%27/%3E%3Cstop offset=%271%27 style=%27stop-color:%233DE3FF%27/%3E%3C/linearGradient%3E%3C/defs%3E%3Cg transform=%27translate(3.8 2.4) scale(1.05)%27%3E%3Cpath d=%27M12.95 5.95L4 20 18.05 11.05A3.6 3.6 0 0012.95 5.95Z%27 fill=%27url(%23g119)%27/%3E%3Ccircle cx=%2715.5%27 cy=%278.5%27 r=%271.25%27 fill=%27%23fff%27 opacity=%27.92%27/%3E%3C/g%3E%3C/svg%3E" width="16" height="16" alt="" data-tauri-drag-region /><span data-tauri-drag-region>Streak</span></div>
  <div class="wc">
    <button aria-label="Minimize" onclick={() => w.minimize()}><Icon n="minus" size={14} /></button>
    <button aria-label="Maximize" onclick={() => w.toggleMaximize()}><Icon n="square" size={13} /></button>
    <button class="x" aria-label="Close" onclick={() => w.close()}><Icon n="close" size={14} /></button>
  </div>
</div>
