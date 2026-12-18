<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import { st } from "../lib/state.svelte";
  import { setUiSettings, type Effect } from "../lib/api";
  let { fx = $bindable() }: { fx: Effect } = $props();
  const cfg = $derived(st.cfg!);
  let accent = $state(localStorage.getItem("accent") ?? "photon");
  let lg = $state(localStorage.getItem("lg") !== "off");
  async function setEffect(e: Effect) {
    try { fx = (await setUiSettings(e)).window_effect; } catch { /* ignore */ }
  }
  function setAccent(a: string) { accent = a; localStorage.setItem("accent", a); (window as any).__applyAccent(a); }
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
  </Card>
</div>
<Card title="Appearance" sub="Applied immediately, stored for this app only." tight>
  <div class="row" style="gap:10px;margin-bottom:12px">
    <button class="opt {accent === 'photon' ? 'on' : ''}" style="flex:1;text-align:left;color:inherit;font:inherit" onclick={() => setAccent("photon")}><span class="rd"></span><div style="flex:1"><b>Photon</b><span class="s">Cyan → violet → magenta</span></div><span style="width:70px;height:14px;border-radius:99px;background:linear-gradient(100deg,#3DE3FF,#7C6CFF 52%,#FF4FD0)"></span></button>
    <button class="opt {accent === 'ember' ? 'on' : ''}" style="flex:1;text-align:left;color:inherit;font:inherit" onclick={() => setAccent("ember")}><span class="rd"></span><div style="flex:1"><b>Ember</b><span class="s">Amber → orange → pink</span></div><span style="width:70px;height:14px;border-radius:99px;background:linear-gradient(100deg,#FFC24D,#FF7A3D 52%,#FF3D6E)"></span></button>
  </div>
  <div class="row-set"><div class="tx"><b>Window effect</b><span>None draws Streak's own background; Mica and Acrylic use Windows materials</span></div><div class="seg">{#each EFFECTS as [id, label]}<button class:on={fx === id} onclick={() => setEffect(id)}>{label}</button>{/each}</div></div>
  <div class="row-set"><div class="tx"><b>Glass refraction</b><span>Liquid-glass distortion behind panels. Turn off to use a plain blur</span></div><input class="sw" type="checkbox" aria-label="Glass refraction" checked={lg} onchange={(e) => setLg(e.currentTarget.checked)} /></div>
</Card>
