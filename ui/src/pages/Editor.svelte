<script lang="ts">
  import { onMount, onDestroy, untrack, tick as flush } from "svelte";
  import Icon from "../lib/Icon.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import OverlayLayer from "../lib/OverlayLayer.svelte";
  import ConfirmDelete from "../lib/ConfirmDelete.svelte";
  import { lib, forget } from "../lib/libraryStore.svelte";
  import {
    editorOpen, listClips, deleteClip, exportEstimate, exportStart, exportCancel, copyFileToClipboard, revealPath, onExportEvent, fileUrl,
    type EditorInfo, type ExportEstimate, type ExportReq, type Preset, type Rect,
  } from "../lib/api";

  let { name, onback, onopen }: { name: string; onback: () => void; onopen: (name: string) => void } = $props();

  type Lane = { index: number; title: string; icon: string; peaks: number[]; gain: number; muted: boolean; solo: boolean; ok: boolean };
  const LANES: Record<number, [string, string]> = { 1: ["Game", "game"], 2: ["Discord", "voice"], 3: ["Music", "music"], 4: ["Mic", "mic"], 5: ["System", "system"] };
  const PRESETS: { id: Preset; title: string; sub: string }[] = [
    { id: "discord", title: "Discord (≤20 MB)", sub: "Re-encoded to fit the free upload limit" },
    { id: "discordNitro", title: "Discord Nitro Basic (≤50 MB)", sub: "Higher quality, 50 MB limit" },
    { id: "youtube", title: "YouTube", sub: "High bitrate, best quality" },
    { id: "original", title: "Original (lossless cut, keeps tracks)", sub: "No re-encode; audio tracks stay separate" },
  ];
  const AUDIO_OFFSET = 0.03; // output latency compensation: audio is scheduled this far ahead of the video clock
  const RESYNC = 0.04;
  const RESEEK = 0.09; // media elements are re-seeked only when clearly off
  const SPEEDS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4];
  // svelte-ignore state_referenced_locally -- parent re-mounts this page per clip via {#key}
  const KEY = `editor:${name}`;

  let info = $state<EditorInfo | null>(null);
  let error = $state("");
  let lanes = $state<Lane[]>([]);
  let dur = $state(0);
  let inS = $state(0);
  let outS = $state(0);
  let cur = $state(0);
  let playing = $state(false);
  let loop = $state(false);
  let speed = $state(1);
  let keepPitch = $state(true);
  let preset = $state<Preset>("discord");
  let video = $state<HTMLVideoElement | null>(null);
  let tlW = $state(0);
  let loaded = $state(false);

  // ---- KeyFraps overlay ----
  let overlayOn = $state(true);
  let overlaySize = $state(100);
  // Scales around the corner or edge the overlay sits at, so that its margin stays.
  let overlayRect = $derived.by((): Rect | null => {
    const o = info?.overlay;
    if (!info || !o) return null;
    const s = overlaySize / 100, w = o.w * s, h = o.h * s;
    const anchor = (pos: number, len: number, full: number) => { const c = (pos + len / 2) / full; return c < 1 / 3 ? 0 : c > 2 / 3 ? 1 : 0.5; };
    return { x: o.x + (o.w - w) * anchor(o.x, o.w, info.width), y: o.y + (o.h - h) * anchor(o.y, o.h, info.height), w, h };
  });

  // ---- audio engine ----
  let ctx: AudioContext | null = null;
  let buffers: (AudioBuffer | null)[] = [];
  let gainNodes: GainNode[] = [];
  let sources: AudioBufferSourceNode[] = [];
  let startCtx = 0, startPos = 0;
  // With "Keep pitch" at another speed, a media element per lane replaces the buffer sources
  // (those cannot keep the pitch). Created on first use, feeding the same gain nodes.
  let elements: HTMLAudioElement[] = [];
  let rate = 1, stretched = false; // of what is playing now, so a speed change cannot skew the clock
  let raf = 0;
  let watchdog: ReturnType<typeof setInterval> | undefined;
  let destroyed = false;

  const effGain = (l: Lane) => {
    const anySolo = lanes.some((x) => x.solo);
    return (anySolo ? l.solo : !l.muted) ? l.gain / 100 : 0;
  };
  $effect(() => {
    lanes.forEach((l, i) => { if (gainNodes[i]) gainNodes[i].gain.value = effGain(l); });
  });

  function stopSources() {
    for (const s of sources) { try { s.stop(); } catch { /* not started */ } s.disconnect(); }
    sources = [];
    for (const el of elements) el?.pause();
  }
  function element(i: number) {
    if (!elements[i]) {
      const el = new Audio();
      el.crossOrigin = "anonymous";
      el.preservesPitch = true;
      el.preload = "auto";
      el.src = fileUrl(info!.tracks.find((t) => t.index === lanes[i].index)!.filePath);
      ctx!.createMediaElementSource(el).connect(gainNodes[i]);
      elements[i] = el;
    }
    return elements[i];
  }
  function startSources(pos: number) {
    if (!ctx) return;
    stopSources();
    rate = speed;
    stretched = keepPitch && rate !== 1;
    if (stretched) {
      const t = pos + AUDIO_OFFSET * rate;
      lanes.forEach((l, i) => {
        if (!l.ok) return;
        const el = element(i);
        if (t >= el.duration) return; // play() would start over
        el.defaultPlaybackRate = el.playbackRate = rate;
        el.currentTime = t;
        el.play().catch(() => {});
      });
      return;
    }
    const lead = 0.02; // lead and AUDIO_OFFSET are wall-clock time
    startCtx = ctx.currentTime + lead;
    startPos = pos + (lead + AUDIO_OFFSET) * rate;
    buffers.forEach((b, i) => {
      if (!b || startPos >= b.duration) return;
      const s = ctx!.createBufferSource();
      s.buffer = b;
      s.playbackRate.value = rate;
      s.connect(gainNodes[i]);
      s.start(startCtx, startPos);
      sources.push(s);
    });
  }
  const audioPos = () => startPos + (ctx!.currentTime - startCtx) * rate;
  function syncElements() {
    const t = video!.currentTime + AUDIO_OFFSET * rate;
    for (const el of elements) {
      if (!el || el.seeking || el.readyState < 3 || el.ended) continue;
      const drift = (el.currentTime - t) / rate; // wall-clock seconds
      if (Math.abs(drift) > RESEEK) el.currentTime = t;
      else {
        // Small offsets are corrected by running slightly faster or slower.
        const r = Math.abs(drift) > 0.01 ? rate * (1 - drift) : rate;
        if (el.playbackRate !== r) el.playbackRate = r;
      }
      if (el.paused && t < el.duration) el.play().catch(() => {});
    }
  }

  function tick() {
    if (!video || !playing) return;
    if (video.readyState) cur = video.currentTime;
    if (loop && cur >= outS) seek(inS);
    raf = requestAnimationFrame(tick);
  }
  function play() {
    if (!video || !info) return;
    if (cur >= outS - 0.05 || cur >= dur - 0.05) seek(inS);
    ctx?.resume();
    if (!video.readyState) video.currentTime = cur; // not loaded yet: sets where it will start
    video.play().catch(() => {});
    startSources(video.currentTime);
    playing = true;
    cancelAnimationFrame(raf);
    raf = requestAnimationFrame(tick);
    clearInterval(watchdog);
    watchdog = setInterval(() => {
      if (!video || !ctx || video.seeking || video.readyState < 3) return;
      if (stretched) syncElements();
      else if (Math.abs(audioPos() - (video.currentTime + AUDIO_OFFSET * rate)) > RESYNC * rate) startSources(video.currentTime);
    }, 40);
  }
  function pause() {
    playing = false;
    cancelAnimationFrame(raf);
    clearInterval(watchdog);
    video?.pause();
    stopSources();
    if (video?.readyState) cur = video.currentTime;
  }
  let flash = $state(false);
  let flashT: ReturnType<typeof setTimeout> | undefined;
  const toggle = () => {
    flash = true; clearTimeout(flashT); flashT = setTimeout(() => (flash = false), 600);
    playing ? pause() : play();
  };
  function seek(t: number) {
    if (!video) return;
    t = Math.max(0, Math.min(dur, t));
    video.currentTime = t;
    cur = t;
    if (playing) startSources(t);
  }
  const step = (d: number) => { flash = false; pause(); seek(cur + d / (info?.fps || 30)); };

  // ---- open / persistence ----
  async function load() {
    error = "";
    try {
      const i = await editorOpen(name);
      if (destroyed) return;
      info = i;
      dur = i.durationS;
      inS = 0; outS = dur;
      lanes = i.tracks.filter((t) => t.index >= 1 && LANES[t.index]).map((t) => ({
        index: t.index, title: LANES[t.index][0], icon: LANES[t.index][1], peaks: t.peaks, gain: 100, muted: false, solo: false, ok: true,
      }));
      try {
        const s = JSON.parse(localStorage.getItem(KEY) ?? "null");
        if (s) {
          inS = Math.max(0, Math.min(s.inS ?? 0, dur)); outS = Math.max(inS + 0.1, Math.min(s.outS ?? dur, dur));
          if (PRESETS.some((p) => p.id === s.preset)) preset = s.preset;
          loop = !!s.loop;
          if (SPEEDS.includes(s.speed)) speed = s.speed;
          keepPitch = s.keepPitch !== false;
          overlayOn = s.overlay ?? true;
          overlaySize = Math.max(50, Math.min(s.overlaySize ?? 100, 200));
          for (const l of lanes) { const t = s.tracks?.[l.index]; if (t) { l.gain = t.gain ?? 100; l.muted = !!t.muted; l.solo = !!t.solo; } }
        }
      } catch { /* ignore corrupt state */ }
      cur = inS;
      loaded = true;
      decodeAll(i);
    } catch (e) { error = String(e); }
  }
  onMount(() => {
    load();
    lib.last = name;
    // Opened from the toast or tray: previous/next go through all clips, which may not be listed yet.
    if (!lib.order.includes(name)) listClips().then((c) => (lib.clips = c)).catch(() => {});
  });
  async function decodeAll(i: EditorInfo) {
    const ac = (ctx = new AudioContext({ latencyHint: "playback" }));
    gainNodes = lanes.map((l) => { const g = ac.createGain(); g.gain.value = effGain(l); g.connect(ac.destination); return g; });
    const decoded = await Promise.all(lanes.map(async (l, k) => {
      const t = i.tracks.find((x) => x.index === l.index)!;
      try {
        const ab = await (await fetch(fileUrl(t.filePath))).arrayBuffer();
        return await ac.decodeAudioData(ab);
      } catch { if (ctx === ac) lanes[k].ok = false; return null; }
    }));
    if (ctx !== ac) return; // released meanwhile
    buffers = decoded;
    if (playing && video) startSources(video.currentTime);
  }

  $effect(() => {
    if (!loaded) return;
    const s = { inS, outS, preset, loop, speed, keepPitch, overlay: overlayOn, overlaySize, tracks: Object.fromEntries(lanes.map((l) => [l.index, { gain: l.gain, muted: l.muted, solo: l.solo }])) };
    try { localStorage.setItem(KEY, JSON.stringify(s)); } catch { /* quota */ }
  });
  $effect(() => { if (video && info) video.src = fileUrl(info.videoUrlPath); });
  $effect(() => {
    const r = speed;
    keepPitch;
    if (!video) return;
    video.defaultPlaybackRate = video.playbackRate = r; // loading a source resets playbackRate
    untrack(() => { if (playing) startSources(video!.currentTime); });
  });

  // Alt+click or double-click puts a slider back to its default.
  const RESET_TIP = "Alt+click or double-click to reset";
  function resettable(node: HTMLInputElement, reset: () => void) {
    const down = (e: MouseEvent) => {
      if (!e.altKey || e.button !== 0 || node.disabled) return;
      e.preventDefault(); // no jump to the clicked position, no drag
      node.focus();
      reset();
    };
    const twice = () => { if (!node.disabled) reset(); };
    node.addEventListener("mousedown", down);
    node.addEventListener("dblclick", twice);
    return { destroy() { node.removeEventListener("mousedown", down); node.removeEventListener("dblclick", twice); } };
  }

  // ---- keyboard ----
  function onkey(e: KeyboardEvent) {
    if (ask) { if (e.key === "Escape") ask = false; return; }
    const t = e.target as HTMLElement;
    if (t.tagName === "INPUT" && (t as HTMLInputElement).type !== "range" && (t as HTMLInputElement).type !== "checkbox") return;
    if (t.tagName === "BUTTON" && (e.key === " " || e.key === "Enter")) return;
    if (t.tagName === "INPUT" && (e.key === "ArrowLeft" || e.key === "ArrowRight")) return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const k = e.key.toLowerCase();
    const a = () => e.preventDefault();
    if (k === " " || k === "k") { a(); toggle(); }
    else if (k === ",") { a(); step(-1); }
    else if (k === ".") { a(); step(1); }
    else if (k === "arrowleft") { a(); seek(cur - 5); }
    else if (k === "arrowright") { a(); seek(cur + 5); }
    else if (k === "j") seek(cur - 10);
    else if (k === "l") seek(cur + 10);
    else if (k === "i") inS = Math.min(cur, outS - 0.1);
    else if (k === "o") outS = Math.max(cur, inS + 0.1);
    else if (k === "escape") onback();
  }

  // ---- timeline ----
  const pct = (t: number) => (dur ? (t / dur) * 100 : 0);
  const fmt = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}.${Math.floor((s % 1) * 10)}`;
  const mmss = (s: number) => `${Math.floor(s / 60)}:${String(Math.round(s % 60)).padStart(2, "0")}`;
  let drag: "seek" | "in" | "out" | null = null;
  let tlEl = $state<HTMLElement | null>(null);
  function tAt(e: PointerEvent) {
    const r = tlEl!.getBoundingClientRect();
    return Math.max(0, Math.min(dur, ((e.clientX - r.left) / r.width) * dur));
  }
  function down(e: PointerEvent, what: "seek" | "in" | "out") {
    e.stopPropagation();
    drag = what;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    move(e);
  }
  function move(e: PointerEvent) {
    if (!drag) return;
    const t = tAt(e);
    if (drag === "seek") seek(t);
    else if (drag === "in") { inS = Math.min(t, outS - 0.1); seek(inS); }
    else { outS = Math.max(t, inS + 0.1); seek(outS); }
  }
  const up = () => (drag = null);
  const MK: Record<string, string> = { kill: "kill", headshot: "headshot", multikill: "multikill", ace: "multikill", death: "death", knockdown: "knockdown" };

  // ---- waveforms ----
  function wave(node: HTMLCanvasElement, p: { l: Lane; w: number; inS: number; outS: number; dur: number }) {
    const draw = (q: typeof p) => {
      const dpr = window.devicePixelRatio || 1, h = 32;
      node.width = Math.max(1, Math.round(q.w * dpr)); node.height = h * dpr;
      const c = node.getContext("2d")!;
      c.scale(dpr, dpr);
      const pk = q.l.peaks, mx = Math.max(1, ...pk);
      const on = q.l.ok && (lanes.some((x) => x.solo) ? q.l.solo : !q.l.muted);
      for (let x = 0; x < q.w; x += 3) {
        const t = (x / q.w) * q.dur;
        const v = pk[Math.min(pk.length - 1, Math.floor((x / q.w) * pk.length))] / mx;
        const bh = Math.max(2, v * h * 0.92);
        const inside = t >= q.inS && t <= q.outS;
        c.fillStyle = `rgba(255,255,255,${(inside ? 0.78 : 0.2) * (on ? 1 : 0.4)})`;
        c.beginPath(); c.roundRect(x, (h - bh) / 2, 2, bh, 1); c.fill();
      }
    };
    draw(p);
    return { update: draw };
  }

  // ---- export ----
  let est = $state<ExportEstimate | null>(null);
  let estErr = $state("");
  let phase = $state<"idle" | "running" | "done" | "error">("idle");
  let progress = $state(0), eta = $state(0), jobId = $state<string | null>(null);
  let result = $state<{ path: string; sizeBytes: number } | null>(null);
  let exportErr = $state("");
  let copied = $state(false);

  function req(): ExportReq {
    const anySolo = lanes.some((l) => l.solo);
    return {
      name, inS, outS, preset, speed, keepPitch,
      overlay: overlayOn,
      overlayRect: overlaySize !== 100 ? (overlayRect ?? undefined) : undefined,
      tracks: lanes.map((l) => ({ index: l.index, gain: l.gain / 100, muted: anySolo ? !l.solo : l.muted })),
    };
  }
  let estSeq = 0, estTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    if (!loaded) return;
    inS; outS; preset; speed;
    clearTimeout(estTimer);
    const my = ++estSeq;
    estTimer = setTimeout(async () => {
      try { const r = await exportEstimate(req()); if (my === estSeq) { est = r; estErr = ""; } }
      catch (e) { if (my === estSeq) { est = null; estErr = String(e); } }
    }, 300);
  });

  async function doExport() {
    pause();
    phase = "running"; progress = 0; eta = 0; jobId = null; exportErr = ""; result = null; copied = false;
    try { jobId = await exportStart(req()); } catch (e) { exportErr = String(e); phase = "error"; }
  }
  async function cancel() {
    if (jobId) { try { await exportCancel(jobId); } catch { /* ignore */ } }
    phase = "idle";
  }
  let unExport: (() => void) | undefined;
  onMount(() => {
    unExport = onExportEvent((ev) => {
      if (phase !== "running" || (jobId !== null && ev.jobId !== jobId)) return;
      jobId ??= ev.jobId;
      if (ev.type === "progress") { progress = ev.progress; eta = ev.etaS; }
      else if (ev.type === "done") { result = { path: ev.path, sizeBytes: ev.sizeBytes }; phase = "done"; }
      else { exportErr = ev.message; phase = "error"; }
    });
  });
  async function copy() {
    if (!result) return;
    try { await copyFileToClipboard(result.path); copied = true; } catch (e) { exportErr = String(e); }
  }
  const mb = (b: number) => (b >= 1073741824 ? `${(b / 1073741824).toFixed(2)} GB` : `${(b / 1048576).toFixed(1)} MB`);

  // Stops playback and lets go of every media file.
  function release() {
    playing = false;
    cancelAnimationFrame(raf);
    clearInterval(watchdog);
    clearTimeout(estTimer);
    estSeq++;
    stopSources();
    for (const el of elements) if (el) { el.removeAttribute("src"); el.load(); }
    elements = [];
    if (video) { video.pause(); video.removeAttribute("src"); video.load(); }
    ctx?.close().catch(() => {});
    ctx = null; buffers = []; gainNodes = [];
  }
  onDestroy(() => {
    destroyed = true;
    unExport?.();
    release();
  });

  // ---- previous / next / delete ----
  // The clips the library showed when this one was opened, else all of them.
  const order = $derived(lib.order.includes(name) ? lib.order : lib.clips.map((c) => c.name));
  const at = $derived(order.indexOf(name));
  let ask = $state(false), deleting = $state(false), delErr = $state("");
  const locked = $derived(phase === "running" || deleting);
  const lockTip = (tip: string) => (phase === "running" ? "Wait for the export to finish" : tip);
  async function doDelete() {
    ask = false;
    if (locked) return;
    deleting = true; delErr = "";
    const next = at < 0 ? undefined : (order[at + 1] ?? order[at - 1]);
    // Windows may refuse to remove a file that is still open.
    loaded = false;
    release();
    info = null; // unmounts the video and the overlay
    await flush();
    try { await deleteClip(name); }
    catch (e) {
      delErr = String(e); deleting = false;
      if (!destroyed) await load();
      return;
    }
    forget(name);
    if (destroyed) return;
    if (next) onopen(next); else onback();
  }
</script>

<svelte:window onkeydown={onkey} />

<div class="ed" inert={ask}>
  <div class="row head">
    <button class="ibtn bd" title="Back to library (Esc)" aria-label="Back" onclick={onback}><Icon n="arrow-left" size={18} /></button>
    <div class="row" style="gap:4px;flex:none">
      <button class="ibtn bd" title={lockTip("Previous clip")} aria-label="Previous clip" disabled={locked || at <= 0} onclick={() => onopen(order[at - 1])}><span class="flip"><Icon n="chev-r" size={16} /></span></button>
      <span class="num sub pos">{at < 0 ? "–" : `${at + 1} / ${order.length}`}</span>
      <button class="ibtn bd" title={lockTip("Next clip")} aria-label="Next clip" disabled={locked || at < 0 || at >= order.length - 1} onclick={() => onopen(order[at + 1])}><Icon n="chev-r" size={16} /></button>
    </div>
    <div style="min-width:0;flex:1">
      <h1 class="h1" style="white-space:nowrap;overflow:hidden;text-overflow:ellipsis">{name}</h1>
      {#if info}<div class="sub">{info.width}×{info.height} · {Math.round(info.fps)} fps · {info.videoCodec.toUpperCase()} · {mmss(dur)}{#if info.markers.length} · {info.markers.length} events{/if}</div>{/if}
    </div>
    <button class="ibtn bd" title={lockTip("Delete clip")} aria-label="Delete clip" disabled={locked} onclick={() => { pause(); ask = true; }}><Icon n="trash" size={16} /></button>
  </div>

  {#if delErr}<div class="note warn"><span>{delErr}</span></div>{/if}
  {#if error}
    <div class="note warn"><span>{error}</span></div>
  {:else if !info}
    <div class="sub" style="padding:40px;text-align:center">{deleting ? "Deleting clip…" : "Opening clip…"}</div>
  {:else}
    <div class="body">
      <div class="left">
        <div class="vid">
          <!-- svelte-ignore a11y_media_has_caption -->
          <video bind:this={video} muted playsinline preload="auto" onclick={toggle}
            onloadedmetadata={() => seek(cur)}
            onseeked={() => { if (video && !playing) cur = video.currentTime; }}
            onended={() => { if (loop) { seek(inS); play(); } else pause(); }}></video>
          {#if info.overlay && overlayRect && overlayOn && video}
            <OverlayLayer main={video} src={fileUrl(info.overlay.filePath)} startS={info.overlay.startS} rect={overlayRect} videoW={info.width} videoH={info.height} />
          {/if}
          <div class="bigplay" class:show={flash} aria-hidden="true"><Icon n={playing ? "play" : "pause"} size={26} /></div>
        </div>

        <div class="glass md row transport">
          <button class="ibtn" title="Previous frame (,)" aria-label="Previous frame" onclick={() => step(-1)}><Icon n="skip-b" size={16} /></button>
          <button class="btn primary playbtn" title="Play / pause (Space)" aria-label={playing ? "Pause" : "Play"} onclick={toggle}><Icon n={playing ? "pause" : "play"} size={18} /></button>
          <button class="ibtn" title="Next frame (.)" aria-label="Next frame" onclick={() => step(1)}><Icon n="skip-f" size={16} /></button>
          <div class="num tm"><b>{fmt(cur)}</b> <span class="sub">/ {fmt(dur)}</span></div>
          <button class="chip {loop ? 'on' : ''}" title="Loop selection" onclick={() => (loop = !loop)}><Icon n="loop" size={14} />Loop</button>
          <div class="row spd">
            <span class="sub">Speed</span>
            <input class="rng sm" type="range" min="0" max={SPEEDS.length - 1} step="1" aria-label="Speed" aria-valuetext="{speed}×" title={RESET_TIP}
              value={SPEEDS.indexOf(speed)} oninput={(e) => (speed = SPEEDS[+e.currentTarget.value])} use:resettable={() => (speed = 1)}
              style="--v:{(SPEEDS.indexOf(speed) / (SPEEDS.length - 1)) * 100}%" />
            <span class="num sub sv">{speed}×</span>
            {#if speed !== 1}
              <button class="chip {keepPitch ? 'on' : ''}" aria-pressed={keepPitch} title="Voices and sounds keep their normal pitch. Off: slower sounds deeper, faster sounds higher." onclick={() => (keepPitch = !keepPitch)}>Keep pitch</button>
            {/if}
          </div>
          <span class="sub hint" title="Space play · ,/. frame · ←/→ 5 s · I/O trim">Space play · ,/. frame · ←/→ 5 s · I/O trim</span>
        </div>

        <div class="glass md tlbox">
          <div class="lcol">
            <div class="tlh"><div class="lbl">Timeline</div><div class="sub">{fmt(inS)} → {fmt(outS)} · {(outS - inS).toFixed(1)} s</div></div>
            {#each lanes as l (l.index)}
              <div class="lane">
                <span class="ln" title={l.ok ? l.title : "Track could not be decoded"}><Icon n={l.icon} size={15} /><span>{l.title}</span>{#if !l.ok}<Icon n="alert" size={13} />{/if}</span>
                <input class="rng sm" type="range" min="0" max="200" step="1" aria-label="{l.title} volume" title={RESET_TIP} use:resettable={() => (l.gain = 100)} bind:value={l.gain} style="--v:{l.gain / 2}%" />
                <span class="num gv">{l.gain}</span>
                <button class="ms {l.muted ? 'on m' : ''}" title="Mute" onclick={() => (l.muted = !l.muted)}>M</button>
                <button class="ms {l.solo ? 'on s' : ''}" title="Solo" onclick={() => (l.solo = !l.solo)}>S</button>
              </div>
            {/each}
          </div>
          <div class="rcol" bind:this={tlEl} bind:clientWidth={tlW}>
            <div class="bar" role="slider" tabindex="-1" aria-label="Scrub" aria-valuenow={cur} onpointerdown={(e) => down(e, "seek")} onpointermove={move} onpointerup={up}>
              <div class="track"></div>
              <div class="sel" style="left:{pct(inS)}%;width:{pct(outS) - pct(inS)}%"></div>
              {#each info.markers as m}
                <button class="mk" style="left:{pct(m.t)}%" title="{m.kind} · {fmt(m.t)}" aria-label={m.kind}
                  onpointerdown={(e) => e.stopPropagation()} onclick={() => seek(m.t - 1)}><Icon n={MK[m.kind] ?? "flag"} size={13} /></button>
              {/each}
            </div>
            {#each lanes as l (l.index)}
              <div class="wv" role="presentation" onpointerdown={(e) => down(e, "seek")} onpointermove={move} onpointerup={up}>
                {#if tlW}<canvas use:wave={{ l, w: tlW, inS, outS, dur }} style="width:{tlW}px;height:32px"></canvas>{/if}
              </div>
            {/each}
            <div class="dim" style="left:0;width:{pct(inS)}%"></div>
            <div class="dim" style="right:0;width:{100 - pct(outS)}%"></div>
            <div class="hd" style="left:{pct(inS)}%" role="slider" tabindex="-1" aria-label="Trim in" aria-valuenow={inS} title="In (I)" onpointerdown={(e) => down(e, "in")} onpointermove={move} onpointerup={up}></div>
            <div class="hd out" style="left:{pct(outS)}%" role="slider" tabindex="-1" aria-label="Trim out" aria-valuenow={outS} title="Out (O)" onpointerdown={(e) => down(e, "out")} onpointermove={move} onpointerup={up}></div>
            <div class="ph" style="left:{pct(cur)}%"></div>
          </div>
        </div>
      </div>

      <aside class="glass md exp">
        <div class="h2">Export</div>
        <div class="sub" style="margin:2px 0 10px">Selection {fmt(inS)} → {fmt(outS)} ({(outS - inS).toFixed(1)} s{#if speed !== 1 && preset !== "original"}&nbsp;→ {((outS - inS) / speed).toFixed(1)} s at {speed}×{/if})</div>
        {#if info.overlay}
          <div class="ovl">
            <div class="row" style="gap:8px"><span style="flex:1">KeyFraps overlay</span><Toggle bind:checked={overlayOn} label="KeyFraps overlay" disabled={phase === "running"} /></div>
            {#if info.overlay.startS > 0.5}
              <div class="note"><Icon n="info" size={14} /><span>Overlay can only be switched from {fmt(info.overlay.startS)}. Streak mode was not recording it before that.</span></div>
            {/if}
            {#if overlayOn}
              <div class="row" style="gap:8px">
                <span class="sub">Size</span>
                <input class="rng sm" type="range" min="50" max="200" step="5" aria-label="Overlay size" title={RESET_TIP} use:resettable={() => (overlaySize = 100)} bind:value={overlaySize} disabled={phase === "running"} style="flex:1;--v:{(overlaySize - 50) / 1.5}%" />
                <span class="num sub">{overlaySize}%</span>
              </div>
            {/if}
          </div>
        {/if}
        <div class="col" style="gap:7px">
          {#each PRESETS as p}
            <button class="opt {preset === p.id ? 'on' : ''}" disabled={phase === "running"} onclick={() => (preset = p.id)} style="text-align:left;font:inherit;color:inherit">
              <span class="rd"></span><span style="flex:1"><b>{p.title}</b><span class="s">{p.sub}</span></span>
            </button>
          {/each}
        </div>

        <div class="estbox">
          {#if est}
            <div class="lbl">Estimated size</div>
            <div class="big num">{mb(est.sizeBytes)}</div>
            <div class="sub">{est.width}×{est.height} · {Math.round(est.fps)} fps · {est.codec} · {Math.round(est.videoKbps)} kbps</div>
          {:else if estErr}
            <div class="err">{estErr}</div>
          {:else}
            <div class="sub">Estimating…</div>
          {/if}
        </div>
        {#if preset === "original"}
          {#if speed !== 1}<div class="note"><Icon n="info" size={14} /><span>Original keeps normal speed. Use another preset to export at {speed}×.</span></div>{/if}
          <div class="note"><Icon n="info" size={14} /><span>Audio tracks are kept separate; gain, mute and solo are not applied.</span></div>
          {#if info.overlay}<div class="note"><Icon n="info" size={14} /><span>Original keeps the overlay as a separate track. Use another preset to burn it in.</span></div>{/if}
        {:else}
          <div class="sub" style="margin-top:8px;font-size:11.5px">Mix = the 5 tracks with the gains, mute and solo set on the left.</div>
        {/if}

        <div style="flex:1"></div>
        {#if phase === "running"}
          <div class="row" style="justify-content:space-between;font-size:12.5px;margin:10px 0 5px"><span>Exporting… {Math.round(progress * 100)}%</span><span class="sub">{eta > 0 ? `~${Math.ceil(eta)} s left` : ""}</span></div>
          <div class="meter" style="--p:{progress * 100}%"><i></i></div>
          <button class="btn" style="margin-top:12px;width:100%" onclick={cancel}><Icon n="close" size={15} />Cancel</button>
        {:else}
          {#if phase === "done" && result}
            <div class="done">
              <div class="row" style="gap:8px"><span class="tag ok">Done</span><b class="num">{mb(result.sizeBytes)}</b></div>
              <div class="sub" style="word-break:break-all;margin:5px 0 9px">{result.path}</div>
              <div class="row" style="gap:8px">
                <button class="btn sm" style="flex:1;min-width:0;padding-inline:8px;white-space:nowrap" onclick={copy}><Icon n={copied ? "check" : "clipboard"} size={14} />{copied ? "Copied" : "Copy to clipboard"}</button>
                <button class="btn sm" style="flex:1;min-width:0;padding-inline:8px;white-space:nowrap" onclick={() => revealPath(result!.path)}><Icon n="folder" size={14} />Show in folder</button>
              </div>
            </div>
          {/if}
          {#if phase === "error" || exportErr}<div class="note warn" style="margin-bottom:8px"><span>{exportErr}</span></div>{/if}
          <button class="btn primary lg" style="width:100%;margin-top:8px" onclick={doExport}><Icon n="export" size={16} />Export</button>
        {/if}
      </aside>
    </div>
  {/if}
</div>

{#if ask}<ConfirmDelete names={[name]} oncancel={() => (ask = false)} onconfirm={doDelete} />{/if}

<style>
  .ed { display: flex; flex-direction: column; gap: 10px; flex: 1; min-height: 0; padding: 0 4px 12px 0; }
  .head { gap: 12px; }
  .head .ibtn:disabled { opacity: 0.4; }
  .flip { display: grid; rotate: 180deg; }
  .pos { min-width: 52px; text-align: center; }
  .body { display: grid; grid-template-columns: minmax(0, 1fr) 300px; gap: 12px; flex: 1; min-height: 0; }
  .left { display: flex; flex-direction: column; gap: 10px; min-width: 0; min-height: 0; }
  .vid { position: relative; flex: 1; min-height: 160px; border-radius: 14px; overflow: hidden; background: #05060a; border: 1px solid var(--line-2); }
  .vid video { width: 100%; height: 100%; object-fit: contain; display: block; background: #05060a; }
  .bigplay { position: absolute; inset: 0; margin: auto; width: 64px; height: 64px; border-radius: 50%; border: 1px solid rgba(255,255,255,.4); background: rgba(10,12,18,.55); color: #fff; display: grid; place-items: center; cursor: default; }
  .bigplay { opacity: 0; pointer-events: none; transition: opacity .35s ease-out; }
  .bigplay.show { opacity: 1; transition: none; }
  .transport { flex-wrap: wrap; gap: 8px; padding: 8px 12px; flex: none; }
  .spd { gap: 7px; }
  .spd input { width: 90px; }
  .sv { min-width: 34px; }
  .playbtn { width: 40px; height: 40px; padding: 0; border-radius: 50%; display: grid; place-items: center; }
  .tm { font-size: 14px; min-width: 130px; margin-left: 4px; }
  .hint { flex: 1 1 0; min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; text-align: right; font-size: 11px; }
  .tlbox { display: grid; grid-template-columns: 290px minmax(0, 1fr); gap: 14px; padding: 12px 14px; flex: none; }
  .lcol, .rcol { display: flex; flex-direction: column; gap: 6px; }
  .tlh { height: 44px; display: flex; flex-direction: column; justify-content: center; }
  .lane { height: 32px; display: grid; grid-template-columns: 84px 1fr 30px 26px 26px; align-items: center; gap: 7px; }
  .ln { display: flex; align-items: center; gap: 6px; font-size: 12.5px; font-weight: 600; min-width: 0; }
  .gv { font-size: 11.5px; text-align: right; color: var(--t2); }
  .ms { width: 26px; height: 26px; padding: 0; border-radius: 7px; border: 1px solid var(--line-2); background: var(--s1); color: var(--t2); font-size: 11px; font-weight: 700; cursor: default; }
  .ms:hover { background: var(--s3); color: var(--t1); }
  .ms.on.m { background: rgba(232,194,122,.22); border-color: var(--warn); color: var(--warn); }
  .ms.on.s { background: rgba(255,255,255,.9); color: #0B0E16; }
  .rcol { position: relative; touch-action: none; user-select: none; }
  .bar { position: relative; height: 44px; cursor: pointer; }
  .track { position: absolute; left: 0; right: 0; bottom: 4px; height: 14px; border-radius: 7px; background: rgba(0,0,0,.3); border: 1px solid var(--line-1); }
  .sel { position: absolute; bottom: 4px; height: 14px; border-radius: 7px; background: rgba(255,255,255,.2); border: 1px solid var(--accent-line); }
  .mk { position: absolute; top: 2px; transform: translateX(-50%); width: 22px; height: 22px; padding: 0; border-radius: 50%; display: grid; place-items: center; border: 1px solid var(--line-2); background: rgba(20,22,32,.8); color: var(--t1); cursor: pointer; }
  .mk:hover { background: var(--s3); border-color: var(--line-hi); }
  .wv { height: 32px; border-radius: 8px; background: rgba(0,0,0,.18); cursor: pointer; overflow: hidden; }
  .wv canvas { display: block; }
  .dim { position: absolute; top: 50px; bottom: 0; background: rgba(5,6,12,.45); pointer-events: none; }
  .hd { position: absolute; top: 20px; bottom: 0; width: 14px; margin-left: -7px; cursor: ew-resize; z-index: 3; }
  .hd::before { content: ""; position: absolute; left: 5px; top: 0; bottom: 0; width: 3px; border-radius: 2px; background: #fff; box-shadow: 0 0 8px rgba(255,255,255,.5); }
  .hd::after { content: ""; position: absolute; left: 1px; top: 2px; width: 11px; height: 16px; border-radius: 4px; background: #fff; }
  .ph { position: absolute; top: 0; bottom: 0; width: 2px; margin-left: -1px; background: var(--info); box-shadow: 0 0 8px var(--info); pointer-events: none; z-index: 4; }
  .ph::before { content: ""; position: absolute; top: 0; left: -4px; border: 5px solid transparent; border-top-color: var(--info); }
  .exp { display: flex; flex-direction: column; padding: 16px; min-height: 0; overflow-y: auto; }
  .ovl { display: flex; flex-direction: column; gap: 8px; margin-bottom: 10px; font-size: 12.5px; font-weight: 600; }
  .estbox { margin-top: 12px; padding: 12px 14px; border-radius: 12px; background: rgba(0,0,0,.25); border: 1px solid var(--line-1); }
  .big { font-size: 26px; font-weight: 700; margin: 2px 0; }
  .done { padding: 10px 12px; margin-top: 10px; border-radius: 12px; background: var(--s1); border: 1px solid var(--line-2); }
  .err { color: var(--danger); font-size: 12px; }
  .note { margin-top: 8px; }
</style>
