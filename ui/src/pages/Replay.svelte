<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import Slider from "../lib/Slider.svelte";
  import Icon from "../lib/Icon.svelte";
  import { st } from "../lib/state.svelte";
  const cfg = $derived(st.cfg!);
  // Buffer length: log scale 10 s .. 600 s.
  const toSec = (p: number) => { const s = 10 * Math.pow(60, p / 100); return s < 60 ? Math.round(s) : Math.round(s / 5) * 5; };
  const toPct = (s: number) => (Math.log(s / 10) / Math.log(60)) * 100;
  let bufPct = $state(0);
  $effect(() => { if (toSec(bufPct) !== cfg.buffer_seconds) bufPct = toPct(cfg.buffer_seconds); });
  $effect(() => { const s = toSec(bufPct); if (s !== cfg.buffer_seconds) cfg.buffer_seconds = s; });
  const mmss = (s: number) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
  const gb = (mb: number) => (mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.round(mb)} MB`);
  async function pick(which: "clips" | "buffer") {
    const dir = await open({ directory: true, multiple: false });
    if (typeof dir !== "string") return;
    if (which === "clips") cfg.clips_dir = dir; else cfg.storage.buffer_dir = dir;
  }
  const step = (key: "ram_limit_mb" | "min_free_ram_mb", d: number) => (cfg[key] = Math.max(256, cfg[key] + d));
  const maxGbPct = $derived(((cfg.storage.cleanup_max_gb - 10) / 1990) * 100);
</script>
<Head title="Replay buffer" sub="How much gameplay is kept, and where." />

<div class="grid2">
  <Card title="Buffer length" sub="How far back a saved clip can reach.">
    <div class="row" style="align-items:baseline;gap:8px;margin-bottom:6px"><span class="num grad-text" style="font-family:var(--font-display);font-size:42px;font-weight:700;letter-spacing:-.02em;line-height:1">{mmss(cfg.buffer_seconds)}</span><span class="t3">min : sec</span></div>
    <Slider bind:value={bufPct} label="Buffer length" />
    <div style="position:relative;height:16px;font-size:11px;color:var(--t3)">{#each [[10,"10 s"],[60,"1 min"],[120,"2 min"],[300,"5 min"],[600,"10 min"]] as [s,l]}<span style="position:absolute;left:{toPct(s as number)}%;transform:translateX(-{toPct(s as number)}%)">{l}</span>{/each}</div>
    <div class="row" style="gap:6px;margin-top:12px">{#each [30, 60, 120, 300] as s}<button class="chip {cfg.buffer_seconds === s ? 'on' : ''}" onclick={() => (cfg.buffer_seconds = s)}>{s < 60 ? `${s} s` : `${s / 60} min`}</button>{/each}</div>
    <div class="sub" style="margin-top:10px">≈ {st.est ? gb(st.est.buffer_ram_mb) : "–"} at current quality.</div>
  </Card>
  <Card title="Storage rule" sub="Where the buffer lives while you play.">
    <div style="font-size:13.5px;line-height:2.1;color:var(--t2)">Keep the buffer in <b style="color:var(--t1)">RAM</b> up to
      <span class="step"><button aria-label="Less" onclick={() => step("ram_limit_mb", -256)}><Icon n="minus" size={12} /></button><span>{gb(cfg.ram_limit_mb)}</span><button aria-label="More" onclick={() => step("ram_limit_mb", 256)}><Icon n="plus" size={12} /></button></span>
      while at least
      <span class="step"><button aria-label="Less" onclick={() => step("min_free_ram_mb", -512)}><Icon n="minus" size={12} /></button><span>{gb(cfg.min_free_ram_mb)}</span><button aria-label="More" onclick={() => step("min_free_ram_mb", 512)}><Icon n="plus" size={12} /></button></span>
      are free, otherwise write to the <b style="color:var(--t1)">SSD</b>.</div>
    <div class="sub" style="margin-top:12px">SSD spill folder</div>
    <div class="row" style="gap:8px;margin-top:6px">
      <label class="field" style="flex:1"><Icon n="folder" size={16} /><input value={cfg.storage.buffer_dir ?? ""} placeholder="<clips folder>\.buffer" oninput={(e) => (cfg.storage.buffer_dir = e.currentTarget.value.trim() || null)} aria-label="Buffer folder" /></label>
      <button class="btn" onclick={() => pick("buffer")}>Browse…</button>
    </div>
  </Card>
</div>

<div class="grid2">
  <Card title="Storage folder" sub="Saved clips are written here.">
    <div class="row" style="gap:8px">
      <label class="field" style="flex:1"><Icon n="folder" size={16} /><input value={cfg.clips_dir ?? ""} placeholder="<streak.exe folder>\Clips" oninput={(e) => (cfg.clips_dir = e.currentTarget.value.trim() || null)} aria-label="Storage folder" /></label>
      <button class="btn" onclick={() => pick("clips")}>Browse…</button>
    </div>
    <div class="sub" style="margin-top:8px;font-size:11.5px">Use an SSD: writing clips to a hard drive during a game can cause stutter.</div>
  </Card>
  <Card title="Auto-cleanup">
    <div class="row" style="gap:12px;margin-bottom:6px"><div style="flex:1"><div style="font-size:13px;font-weight:500">Delete oldest clips when the library is full</div><div class="sub">Favorites are never deleted.</div></div><Toggle bind:checked={cfg.storage.cleanup_enabled} label="Auto-cleanup" /></div>
    <div style:opacity={cfg.storage.cleanup_enabled ? 1 : 0.45}>
      <div class="row" style="justify-content:space-between;align-items:baseline;margin-top:12px"><span class="lbl">Library limit</span><span class="num" style="font-size:20px;font-weight:700">{cfg.storage.cleanup_max_gb} GB</span></div>
      <input class="rng" type="range" min="10" max="2000" step="10" aria-label="Library limit" bind:value={cfg.storage.cleanup_max_gb} style="--v:{maxGbPct}%" disabled={!cfg.storage.cleanup_enabled} />
      <div class="ticks"><span>10 GB</span><span>500 GB</span><span>1 TB</span><span>2 TB</span></div>
    </div>
  </Card>
</div>
