<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import Updates from "../lib/Updates.svelte";
  import { st } from "../lib/state.svelte";
  import { setUiSettings, getUiSettings, openLicenses, type Effect, type Theme } from "../lib/api";
  import { applyTheme } from "../lib/theme";
  import { hoverWholeClip, setHoverWholeClip } from "../lib/trim";
  let { fx = $bindable() }: { fx: Effect } = $props();
  const cfg = $derived(st.cfg!);
  let theme = $state<Theme>((document.documentElement.dataset.theme as Theme) ?? "frost");
  let lg = $state(localStorage.getItem("lg") !== "off");
  async function setEffect(e: Effect) {
    try { fx = (await setUiSettings({ window_effect: e, theme })).window_effect; } catch { /* ignore */ }
  }
  async function setTheme(t: Theme) {
    theme = t; applyTheme(t);
    try { await setUiSettings({ window_effect: fx, theme: t }); } catch { /* ignore */ }
  }
  const THEMES: [Theme, string, string, string][] = [
    ["frost", "Frost", "White and silver", "linear-gradient(100deg,#fff,#D5DCEB 60%,#9AA6C0)"],
    ["photon", "Photon", "Cyan, violet, magenta", "linear-gradient(100deg,#3DE3FF,#7C6CFF 52%,#FF4FD0)"],
    ["ember", "Ember", "Amber, orange, pink", "linear-gradient(100deg,#FFC24D,#FF7A3D 52%,#FF3D6E)"],
  ];
  let whole = $state(hoverWholeClip());
  function setHover(v: boolean) { whole = v; setHoverWholeClip(v); }
  function setLg(on: boolean) { lg = on; localStorage.setItem("lg", on ? "on" : "off"); document.documentElement.classList.toggle("no-lg", !on); }
  const EFFECTS: [Effect, string][] = [["none", "None"], ["mica", "Mica"], ["acrylic", "Acrylic"]];
</script>
<Head title="General" sub="Startup, feedback and appearance." />
<div class="grid2">
  <Card title="Startup" tight>
    <div class="row-set"><div class="tx"><b>Start with Windows</b><span>Launches the recorder in the tray when you sign in</span></div><Toggle bind:checked={cfg.general.autostart} label="Start with Windows" /></div>
  </Card>
  <Card title="Feedback" tight>
    <div class="row-set"><div class="tx"><b>Save sound</b><span>Short click when a clip is saved</span></div><Toggle bind:checked={cfg.general.save_sound} label="Save sound" /></div>
    <div class="row-set"><div class="tx"><b>Show “Clip saved” toast</b><span>Hidden from screen captures</span></div><Toggle bind:checked={cfg.general.toast} label="Toast" /></div>
    <div class="row-set"><div class="tx"><b>Sound for auto clips</b><span>Play the save sound for automatic event clips</span></div><Toggle checked={cfg.general.auto_clip_sound ?? true} onchange={(v) => (cfg.general.auto_clip_sound = v)} label="Sound for auto clips" /></div>
    <div class="row-set"><div class="tx"><b>Toast for auto clips</b><span>Show the toast for automatic event clips</span></div><Toggle checked={cfg.general.auto_clip_toast ?? true} onchange={(v) => (cfg.general.auto_clip_toast = v)} label="Toast for auto clips" /></div>
  </Card>
</div>
<Card title="Appearance" sub="Applied immediately, stored for this app only." tight>
  <div class="row" style="gap:10px;margin-bottom:12px">
    {#each THEMES as [id, name, desc, grad]}
      <button class="opt {theme === id ? 'on' : ''}" style="flex:1;text-align:left;color:inherit;font:inherit" onclick={() => setTheme(id)}><span class="rd"></span><div style="flex:1"><b>{name}</b><span class="s">{desc}</span></div><span style="width:48px;height:14px;border-radius:99px;background:{grad}"></span></button>
    {/each}
  </div>
  <div class="row-set"><div class="tx"><b>Window effect</b><span>None draws Streak's own background; Mica and Acrylic use Windows materials</span></div><div class="seg">{#each EFFECTS as [id, label]}<button class:on={fx === id} onclick={() => setEffect(id)}>{label}</button>{/each}</div></div>
  <div class="row-set"><div class="tx"><b>Hover preview</b><span>What a trimmed clip plays when you point at it in the library</span></div><div class="seg"><button class:on={!whole} onclick={() => setHover(false)}>In to Out</button><button class:on={whole} onclick={() => setHover(true)}>Whole clip</button></div></div>
  <div class="row-set"><div class="tx"><b>Glass refraction</b><span>Liquid-glass distortion behind panels. Turn off to use a plain blur</span></div><input class="sw" type="checkbox" aria-label="Glass refraction" checked={lg} onchange={(e) => setLg(e.currentTarget.checked)} /></div>
</Card>
<Updates {fx} {theme} />
<Card title="About" tight>
  <div class="row-set"><div class="tx"><b>Licenses</b><span>Open-source licenses and notices (FFmpeg, Rust crates, UI packages)</span></div><div class="seg"><button onclick={() => openLicenses().catch(() => {})}>Open</button></div></div>
</Card>
