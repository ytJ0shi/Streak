<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import Icon from "../lib/Icon.svelte";
  import { st } from "../lib/state.svelte";
  import { listRunningApps } from "../lib/api";
  const cfg = $derived(st.cfg!);
  type Key = "game_apps" | "discord_apps" | "music_apps";
  const TRACKS: [Key, string, string, string][] = [
    ["game_apps", "Game", "Games and apps routed to the game track", "game"],
    ["discord_apps", "Discord", "Voice chat", "voice"],
    ["music_apps", "Music", "Background music", "music"],
  ];
  let adding = $state<Key | null>(null);
  let draft = $state("");
  let running = $state<string[]>([]);
  async function openAdd(k: Key) {
    adding = adding === k ? null : k; draft = "";
    if (adding) { try { running = await listRunningApps(); } catch { running = []; } }
  }
  function add(k: Key, exe: string) {
    let e = exe.trim();
    if (!e) return;
    if (!/\.exe$/i.test(e)) e += ".exe";
    if (!cfg.audio[k].some((x) => x.toLowerCase() === e.toLowerCase())) cfg.audio[k] = [...cfg.audio[k], e];
    adding = null; draft = "";
  }
  const remove = (k: Key, e: string) => (cfg.audio[k] = cfg.audio[k].filter((x) => x !== e));
  const suggestions = $derived(running.filter((r) => r.toLowerCase().includes(draft.toLowerCase())).slice(0, 60));
  const CHANNELS: ["auto" | "left" | "right" | "mix", string][] = [["auto", "Auto"], ["left", "Left"], ["right", "Right"], ["mix", "Mix"]];
  const gain = $derived(cfg.audio.mic_gain_db ?? 0);
  const barPct = $derived(((cfg.audio.bitrate_kbps - 64) / (320 - 64)) * 100);
</script>
<Head title="Audio" sub="Map apps to tracks and set up your microphone." />
<section class="glass md card" style="padding:16px 18px">
  <div class="card-h"><div><h2 class="h2">Audio tracks</h2><div class="sub" style="margin-top:2px">Each track is saved separately so you can mix or mute it in the editor.</div></div></div>
  <div style="margin:0 -18px -16px;border-top:1px solid var(--line-1)">
    <div class="tr"><span></span><span class="lbl">Track</span><span class="lbl">Apps mapped to it (exe names)</span><span></span></div>
    <div class="tr"><span class="tico"><Icon n="master" /></span><div><div style="font-weight:600;font-size:13px">Master</div><div class="sub" style="font-size:11.5px">Final mix of all tracks</div></div><span class="t3" style="font-size:12px">Always recorded · mixes every track below</span><span></span></div>
    {#each TRACKS as [key, name, desc, ic]}
      <div class="tr">
        <span class="tico"><Icon n={ic} /></span>
        <div><div style="font-weight:600;font-size:13px">{name}</div><div class="sub" style="font-size:11.5px">{desc}</div></div>
        <div class="row" style="gap:6px;flex-wrap:wrap">
          {#each cfg.audio[key] as e}
            <span class="appchip"><i>{e[0].toUpperCase()}</i>{e}<button aria-label="Remove {e}" onclick={() => remove(key, e)}><Icon n="close" size={11} /></button></span>
          {/each}
          <span class="dropdown">
            <button class="addchip" onclick={() => openAdd(key)}><Icon n="plus" size={12} />Add app</button>
            {#if adding === key}
              <div class="menu" style="min-width:240px">
                <label class="field" style="margin:2px 2px 6px;height:30px"><input placeholder="name.exe" bind:value={draft} onkeydown={(e) => e.key === "Enter" && add(key, draft)} aria-label="Executable name" /></label>
                {#if draft.trim()}<button onclick={() => add(key, draft)}>Add "{draft.trim()}"</button>{/if}
                <div class="lbl" style="padding:4px 10px">Running apps</div>
                {#each suggestions as r}<button onclick={() => add(key, r)}>{r}</button>{:else}<div class="sub" style="padding:4px 10px">None found</div>{/each}
              </div>
            {/if}
          </span>
        </div>
        <span></span>
      </div>
    {/each}
    <div class="tr"><span class="tico"><Icon n="mic" /></span><div><div style="font-weight:600;font-size:13px">Mic</div><div class="sub" style="font-size:11.5px">Your microphone</div></div><span class="t2" style="font-size:12.5px">{cfg.audio.mic_device ?? "Default capture device"}</span><div class="row" style="justify-content:flex-end"><Toggle bind:checked={cfg.audio.mic_enabled} label="Mic" /></div></div>
    <div class="tr"><span class="tico"><Icon n="system" /></span><div><div style="font-weight:600;font-size:13px">System</div><div class="sub" style="font-size:11.5px">Everything else</div></div><span class="appchip"><i>W</i>Other apps &amp; Windows sounds</span><span></span></div>
  </div>
</section>
<div class="grid2">
  <Card title="Microphone">
    <div class="lbl" style="margin-bottom:8px">Device name</div>
    <label class="field"><Icon n="mic" size={16} /><input placeholder="Default capture device" value={cfg.audio.mic_device ?? ""} oninput={(e) => (cfg.audio.mic_device = e.currentTarget.value.trim() || null)} aria-label="Microphone device" /></label>
    <div class="sub" style="margin-top:6px;font-size:11.5px">Friendly device name as shown in Windows sound settings. Empty uses the default.</div>
  </Card>
  <Card title="Microphone channel & gain">
    <div class="lbl" style="margin-bottom:8px">Channel</div>
    <div class="seg full">{#each CHANNELS as [id, label]}<button class:on={(cfg.audio.mic_channel ?? "auto") === id} onclick={() => (cfg.audio.mic_channel = id)}>{label}</button>{/each}</div>
    <div class="sub" style="margin:6px 0 12px;font-size:11.5px">Auto picks the louder channel. Use Left or Right if your interface records the mic on one side only.</div>
    <div class="row" style="justify-content:space-between;align-items:baseline"><span class="lbl">Gain</span><span class="num" style="font-size:18px;font-weight:700">{gain > 0 ? "+" : ""}{gain} dB</span></div>
    <input class="rng" type="range" min="-20" max="20" step="1" aria-label="Mic gain" value={gain} oninput={(e) => (cfg.audio.mic_gain_db = +e.currentTarget.value)} style="--v:{((gain + 20) / 40) * 100}%" />
    <div class="ticks"><span>−20</span><span>0</span><span>+20</span></div>
  </Card>
</div>
<div class="grid2">
  <Card title="Quality">
    <div class="row" style="justify-content:space-between;align-items:baseline"><span class="lbl">AAC bitrate per track</span><span class="num" style="font-size:18px;font-weight:700">{cfg.audio.bitrate_kbps} kbps</span></div>
    <input class="rng" type="range" min="64" max="320" step="16" aria-label="Audio bitrate" bind:value={cfg.audio.bitrate_kbps} style="--v:{barPct}%" />
    <div class="ticks"><span>64</span><span>160</span><span>320</span></div>
  </Card>
</div>
