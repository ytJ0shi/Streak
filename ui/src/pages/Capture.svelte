<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import { onMount } from "svelte";
  import { st } from "../lib/state.svelte";
  import { monitorThumbnail } from "../lib/api";
  const cfg = $derived(st.cfg!);
  const PRESETS = ["Tiny", "Low", "Medium", "High", "Max"] as const;
  const qi = $derived(Math.max(0, PRESETS.indexOf(cfg.quality as (typeof PRESETS)[number])));
  const nativeH = $derived((st.monitors.find((m) => m.index === cfg.monitor) ?? st.monitors[0])?.height ?? 1080);
  const gb = (mb: number) => (mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.round(mb)} MB`);
  let thumbs = $state<Record<number, string>>({});
  async function refreshThumbs() {
    if (document.hidden) return;
    for (const m of st.monitors) {
      try { thumbs[m.index] = await monitorThumbnail(m.index); } catch { /* keep old */ }
    }
  }
  onMount(() => {
    refreshThumbs();
    const t = setInterval(refreshThumbs, 5000);
    const vis = () => !document.hidden && refreshThumbs();
    document.addEventListener("visibilitychange", vis);
    return () => { clearInterval(t); document.removeEventListener("visibilitychange", vis); };
  });
  $effect(() => { if (st.monitors.length && !Object.keys(thumbs).length) refreshThumbs(); });
  const CODECS: [string, string, string][] = [
    ["Hevc", "HEVC (H.265)", "Best quality per MB · hardware encoded"],
    ["H264", "H.264", "Plays everywhere · larger files"],
    ["Av1", "AV1", "Smallest files · needs RDNA3 / RTX 40 or newer"],
  ];
</script>
<Head title="Capture" sub="What Streak records and how it is encoded." />

<Card title="Monitor" sub="Streak records this monitor.">
  <div class="row" style="gap:34px;align-items:flex-end;justify-content:center;padding:6px 0 2px;flex-wrap:wrap">
    {#each st.monitors as m}
      {@const land = m.width >= m.height}
      <button class="mon {cfg.monitor === m.index ? 'on' : ''}" style="width:{land ? 154 : 120}px" onclick={() => (cfg.monitor = m.index)}>
        <div class="scr" style="width:{land ? 154 : 52}px;height:88px;margin:0 auto">
          {#if thumbs[m.index]}<img src={thumbs[m.index]} alt="" draggable="false" style="position:absolute;inset:0;width:100%;height:100%;object-fit:cover" />{:else}<div style="position:absolute;inset:0;background:linear-gradient(135deg,#27305e,#6aa6e8);opacity:.85"></div>{/if}<span class="n">{m.index + 1}</span>
        </div><div class="stand"></div>
        <div style="font-size:12px;font-weight:600;margin-top:6px">Monitor {m.index + 1}{m.primary ? " · Primary" : ""}</div>
        <div class="sub num" style="font-size:11px">{m.width}×{m.height}{m.refresh_hz ? ` · ${m.refresh_hz} Hz` : ""}</div>
      </button>
    {:else}<span class="sub">No monitors found.</span>{/each}
  </div>
  <div class="row" style="gap:8px;margin-top:12px"><Toggle bind:checked={cfg.capture_cursor} label="Capture cursor" /><span class="t2" style="font-size:12.5px">Capture the mouse cursor</span></div>
</Card>

<div class="grid2">
  <Card title="Resolution & frame rate">
    <div class="col" style="gap:14px">
      <div><div class="lbl" style="margin-bottom:8px">Resolution</div>
        <div class="seg full">
          <button class:on={cfg.resolution === "Native"} onclick={() => (cfg.resolution = "Native")}>Native · {nativeH}p</button>
          <button class:on={cfg.resolution === "P900"} onclick={() => (cfg.resolution = "P900")}>900p</button>
          <button class:on={cfg.resolution === "P720"} onclick={() => (cfg.resolution = "P720")}>720p</button>
        </div></div>
      <div><div class="lbl" style="margin-bottom:8px">Frame rate</div>
        <div class="seg full">{#each [30, 60, 120, 144] as f}<button class:on={cfg.fps === f} onclick={() => (cfg.fps = f)}>{f}</button>{/each}</div>
        <div class="sub" style="margin-top:8px;font-size:11.5px">120 and 144 fps roughly double bitrate and RAM use.</div></div>
    </div>
  </Card>
  <Card title="Codec">
    <div class="col" style="gap:6px">
      {#each CODECS as [id, name, desc]}
        <button class="opt {cfg.codec === id ? 'on' : ''}" style="text-align:left;color:inherit;font:inherit" onclick={() => (cfg.codec = id as typeof cfg.codec)}>
          <span class="rd"></span><div style="flex:1"><b>{name}</b><span class="s">{desc}</span></div>{#if id === "Hevc"}<span class="tag acc">Default</span>{/if}
        </button>
      {/each}
    </div>
  </Card>
</div>

<Card title="Quality" sub="Higher quality uses more disk and RAM.">
  <div class="row" style="gap:28px;align-items:center">
    <div style="flex:1.3">
      <div class="row" style="justify-content:space-between;margin-bottom:2px"><span class="lbl">Tiny</span><span class="tag acc">{cfg.quality === "Custom" ? "Custom" : cfg.quality}</span><span class="lbl">Max</span></div>
      <input class="rng" type="range" min="0" max="4" step="1" aria-label="Quality" value={qi}
        style="--v:{(qi / 4) * 100}%" oninput={(e) => (cfg.quality = PRESETS[+e.currentTarget.value])} />
      <div class="ticks">{#each PRESETS as p}<span>{p}</span>{/each}</div>
      <div class="row" style="gap:8px;margin-top:10px">
        <button class="chip {cfg.quality === 'Custom' ? 'on' : ''}" onclick={() => (cfg.quality = "Custom")}>Custom</button>
        {#if cfg.quality === "Custom"}
          <label class="field" style="width:130px"><input type="number" min="500" max="200000" step="500" bind:value={cfg.custom_bitrate_kbps} aria-label="Custom bitrate" /><span class="sub">kbps</span></label>
        {/if}
      </div>
    </div>
    <div class="row" style="flex:1.7;gap:10px">
      <div class="panel stat"><div class="lbl">Bitrate</div><div class="v">{st.est ? (st.est.video_kbps / 1000).toFixed(1) : "–"} Mbps</div></div>
      <div class="panel stat"><div class="lbl">Disk</div><div class="v">≈ {st.est ? gb(st.est.mb_per_min) : "–"}<small>/min</small></div></div>
      <div class="panel stat"><div class="lbl">Buffer RAM</div><div class="v">≈ {st.est ? gb(st.est.buffer_ram_mb) : "–"}</div><div class="sub" style="font-size:11px">for {Math.floor(cfg.buffer_seconds / 60)}:{String(cfg.buffer_seconds % 60).padStart(2, "0")}</div></div>
      <div class="panel stat"><div class="lbl">30 s clip</div><div class="v">≈ {st.est ? gb(st.est.clip30_mb) : "–"}</div></div>
    </div>
  </div>
  <div class="sub" style="margin-top:10px;font-size:11.5px">Includes 6 audio tracks at {cfg.audio.bitrate_kbps} kbps.{st.est ? ` Output ${st.est.out_w}×${st.est.out_h}.` : ""}</div>
</Card>

<Card title="Advanced" sub="Encoder used for recording. Auto picks the right one for your GPU.">
  <div class="row" style="gap:14px;align-items:center">
    <span class="lbl">Encoder</span>
    <div class="seg">
      {#each [["auto", "Auto"], ["amf", "AMD AMF"], ["nvenc", "NVIDIA NVENC"], ["mf", "Windows Media Foundation"]] as [id, name]}
        <button class:on={(cfg.encoder ?? "auto") === id} onclick={() => (cfg.encoder = id as typeof cfg.encoder)}>{name}</button>
      {/each}
    </div>
    {#if st.status?.encoder}<span class="tag acc">Active: {st.status.encoder}</span>{/if}
  </div>
  <div class="sub" style="margin-top:8px;font-size:11.5px">Changes apply after the recorder restarts. If the chosen encoder isn't available, Streak falls back automatically.</div>
</Card>
