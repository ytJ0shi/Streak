<script lang="ts">
  import { onMount } from "svelte";
  import sprite from "../../design/ui-kit/icons-sprite.svg?raw";
  import Icon from "./lib/Icon.svelte";
  import TitleBar from "./TitleBar.svelte";
  import StatusStrip from "./StatusStrip.svelte";
  import Library from "./pages/Library.svelte";
  import Settings from "./pages/Settings.svelte";
  import Editor from "./pages/Editor.svelte";
  import { loadConfig, refreshStatus } from "./lib/state.svelte";
  import { getUiSettings, takePendingOpen, onOpenClip, type Effect } from "./lib/api";
  import { applyTheme } from "./lib/theme";
  import { lib } from "./lib/libraryStore.svelte";
  import { upd, checkForUpdate } from "./lib/update.svelte";
  import WhatsNew from "./lib/WhatsNew.svelte";
  import { whatsNew } from "./lib/releaseNotes.svelte";

  let route = $state<"library" | "settings" | "editor">("library");
  let editing = $state("");
  let waiting = $state(""); // clip opened from the toast while the folder export dialog is up
  $effect(() => {
    if (lib.exporting || !waiting) return;
    lib.order = []; editing = waiting; waiting = ""; route = "editor";
  });
  let section = $state("capture");
  let fx = $state<Effect>("none");
  const SECTIONS: [string, string, string][] = [
    ["capture", "Capture", "monitor"], ["replay", "Replay buffer", "clock"], ["audio", "Audio", "headphones"],
    ["hotkeys", "Hotkeys", "keyboard"], ["games", "Games", "kill"], ["general", "General", "settings"],
  ];

  onMount(() => {
    const lg = CSS.supports("backdrop-filter", "url(#lg) blur(1px)") && localStorage.getItem("lg") !== "off";
    document.documentElement.classList.toggle("no-lg", !lg);
    applyTheme("frost");
    getUiSettings().then((s) => {
      fx = s.window_effect; applyTheme(s.theme);
      upd.auto = s.auto_update_check ?? true;
      if (upd.auto) checkForUpdate(true);
    }).catch(() => {});
    const mockClip = import.meta.env.DEV && !("__TAURI_INTERNALS__" in window) ? new URLSearchParams(location.search).get("editor") : null;
    if (mockClip) { editing = mockClip; route = "editor"; } // dev-only: open the editor against lib/editorMock.ts
    const openClip = (n: string) => { if (lib.exporting) { waiting = n; return; } lib.order = []; editing = n; route = "editor"; }; // previous/next go through all clips
    takePendingOpen().then((n) => { if (n) openClip(n); }).catch(() => {}).finally(() => (whatsNew.ready = true));
    const unlisten = onOpenClip((n) => { openClip(n); takePendingOpen().catch(() => {}); });
    loadConfig();
    refreshStatus();
    const t = setInterval(() => { if (!document.hidden) refreshStatus(); }, 2000);
    return () => { clearInterval(t); unlisten.then((u) => u()).catch(() => {}); };
  });
</script>

<div class="sprite" aria-hidden="true">{@html sprite}</div>
<svg width="0" height="0" style="position:absolute" aria-hidden="true">
  <filter id="lg" x="0" y="0" width="100%" height="100%" color-interpolation-filters="sRGB">
    <feTurbulence type="fractalNoise" baseFrequency="0.011 0.016" numOctaves="2" seed="7" result="n" />
    <feDisplacementMap in="SourceGraphic" in2="n" scale="12" xChannelSelector="R" yChannelSelector="G" />
  </filter>
</svg>

<div class="win fx-{fx}" style="width:100vw;height:100vh">
  <div class="mica"></div>
  <TitleBar />
  <WhatsNew home={route === "library"} />
  <div class="layout">
    <aside class="glass side">
      <button class="nav {route === 'library' || route === 'editor' ? 'on' : ''}" onclick={() => (route = "library")} style="border:0;background:none;font:inherit"><Icon n="library" /><span>Library</span></button>
      <button class="nav {route === 'settings' ? 'on' : ''}" onclick={() => (route = "settings")} style="border:0;background:none;font:inherit"><Icon n="settings" /><span>Settings</span></button>
      {#if route === "settings"}
        <div class="lbl" style="padding:12px 10px 4px">Settings</div>
        {#each SECTIONS as [id, name, ic]}
          <button class="nav {section === id ? 'on' : ''}" onclick={() => (section = id)} style="border:0;background:none;font:inherit;height:32px"><Icon n={ic} size={16} /><span>{name}</span></button>
        {/each}
      {/if}
      <div style="flex:1"></div>
      {#if upd.version}
        <button class="nav" onclick={() => { section = "general"; route = "settings"; }} style="border:0;background:none;font:inherit;height:32px"><Icon n="refresh" size={16} /><span>Update to {upd.version}</span></button>
      {/if}
      <div class="sub" style="padding:6px 10px;font-size:11px">Streak {__APP_VERSION__}</div>
    </aside>
    <main class="col" style="flex:1;gap:12px;padding-top:2px;min-height:0">
      {#if route !== "editor"}<StatusStrip />{/if}
      {#if route === "library"}<Library onsettings={() => { section = "replay"; route = "settings"; }} onedit={(n: string) => { editing = n; route = "editor"; }} />
      {:else if route === "editor"}{#key editing}<Editor name={editing} onback={() => (route = "library")} onopen={(n: string) => (editing = n)} />{/key}
      {:else}<Settings {section} bind:fx />{/if}
    </main>
  </div>
</div>
