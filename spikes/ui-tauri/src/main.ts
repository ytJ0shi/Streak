import "./style.css";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const v = $<HTMLVideoElement>("v");
const logEl = $("log");
const results: Record<string, unknown> = {};
const log = (s: string) => { logEl.textContent += s + "\n"; logEl.scrollTop = 1e9; console.log(s); };

interface Track { index: number; title: string; path: string }
interface Prepared { video: string; tracks: Track[]; remux_ms: number }

let ctx: AudioContext | null = null;
let buffers: AudioBuffer[] = [];
let gains: GainNode[] = [];
let sources: AudioBufferSourceNode[] = [];
let startCtx = 0, startPos = 0, playing = false;
let maxDrift = 0;
const driftSamples: number[] = [];

const audioPos = () => startPos + (ctx!.currentTime - startCtx);
const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));

function stopSources() { sources.forEach(s => { try { s.stop(); } catch { /* */ } s.disconnect(); }); sources = []; }
function startSources(pos: number) {
  stopSources();
  startCtx = ctx!.currentTime + 0.02; startPos = pos;
  sources = buffers.map((b, i) => {
    const s = ctx!.createBufferSource(); s.buffer = b; s.connect(gains[i]);
    s.start(startCtx, pos); return s;
  });
}
function playAll() {
  if (!ctx) return;
  ctx.resume();
  v.play(); startSources(v.currentTime); playing = true; $("playbtn").textContent = "Pause";
}
function pauseAll() { v.pause(); stopSources(); playing = false; $("playbtn").textContent = "Play"; }

// drift watchdog: audio clock vs video clock
setInterval(() => {
  if (!playing || !ctx || v.seeking || v.readyState < 3) return;
  const d = audioPos() - v.currentTime;
  driftSamples.push(d); maxDrift = Math.max(maxDrift, Math.abs(d));
  if (Math.abs(d) > 0.04) startSources(v.currentTime); // resync
  $("time").textContent = v.currentTime.toFixed(2);
  ($("seek") as HTMLInputElement).value = String(v.currentTime / v.duration * 1000);
}, 100);
v.addEventListener("seeked", () => { if (playing) startSources(v.currentTime); });
$("playbtn").onclick = () => playing ? pauseAll() : playAll();
$("seek").oninput = e => { v.currentTime = Number((e.target as HTMLInputElement).value) / 1000 * v.duration; };

async function load(kind: string) {
  pauseAll();
  const t0 = performance.now();
  const path = await invoke<string>("default_clip", { kind });
  v.src = convertFileSrc(path);
  const vready = new Promise<void>((res, rej) => {
    v.onloadeddata = () => res();
    v.onerror = () => rej(new Error(`video error code ${v.error?.code} ${v.error?.message}`));
  });
  const prep = await invoke<Prepared>("prepare_clip", { path });
  const t1 = performance.now();
  ctx = ctx ?? new AudioContext({ latencyHint: "playback" });
  const tracks = prep.tracks;
  buffers = await Promise.all(tracks.map(async t => {
    const ab = await (await fetch(convertFileSrc(t.path))).arrayBuffer();
    return ctx!.decodeAudioData(ab);
  }));
  const t2 = performance.now();
  gains.forEach(g => g.disconnect());
  gains = tracks.map(() => { const g = ctx!.createGain(); g.connect(ctx!.destination); return g; });
  const box = $("tracks"); box.innerHTML = "";
  tracks.forEach((t, i) => {
    const row = document.createElement("div"); row.className = "trk";
    row.innerHTML = `<span>${t.title}</span><input type="range" min="0" max="1" step="0.01" value="${i === 0 ? 0 : 1}"><span>${i === 0 ? 0 : 100}</span>`;
    const inp = row.querySelector("input")!, lab = row.children[2];
    const apply = () => { gains[i].gain.value = Number(inp.value); lab.textContent = String(Math.round(Number(inp.value) * 100)); };
    inp.oninput = apply; apply(); box.appendChild(row);
  });
  let videoErr: string | null = null;
  try { await vready; } catch (e) { videoErr = String(e); }
  const t3 = performance.now();
  const r = { kind, remux_ms: prep.remux_ms, remux_roundtrip_ms: Math.round(t1 - t0), decode_audio_ms: Math.round(t2 - t1),
    total_open_ms: Math.round(t3 - t0), videoErr, dur: v.duration, vw: v.videoWidth, vh: v.videoHeight };
  log(JSON.stringify(r)); return r;
}
$("load").onclick = () => load(($("clipsel") as HTMLSelectElement).value);
document.querySelectorAll<HTMLButtonElement>("button[data-fx]").forEach(b =>
  b.onclick = () => invoke("set_effect", { name: b.dataset.fx }).catch(e => log("fx err " + e)));

async function caps() {
  const out: Record<string, unknown> = {};
  for (const [k, ct] of [["hevc", 'video/mp4; codecs="hvc1.1.6.L120.90"'], ["h264", 'video/mp4; codecs="avc1.640028"']] as const) {
    const mc = await navigator.mediaCapabilities.decodingInfo({ type: "file",
      video: { contentType: ct, width: 1920, height: 1080, framerate: 60, bitrate: 20_000_000 } }).catch(e => String(e));
    out[k] = { canPlayType: v.canPlayType(ct), mediaCapabilities: mc };
  }
  return out;
}

async function autotest() {
  results.ua = navigator.userAgent;
  results.caps = await caps();
  for (const kind of ["hevc", "h264"]) {
    const r: Record<string, unknown> = {};
    try {
      Object.assign(r, await load(kind));
      if (r.videoErr) { results[kind] = r; continue; }
      driftSamples.length = 0; maxDrift = 0;
      v.currentTime = 0; await sleep(300);
      playAll(); await sleep(1500);
      const q0 = v.getVideoPlaybackQuality();
      // seek stress: 8 seeks while playing; measure drift 600ms after each
      const seekDrift: number[] = [];
      for (const p of [20, 3, 14, 27, 1, 9, 22, 5]) {
        v.currentTime = p; await sleep(700);
        seekDrift.push(Math.round((audioPos() - v.currentTime) * 1000));
      }
      // long run: play from 0 for ~25s without seeking
      driftSamples.length = 0; maxDrift = 0;
      v.currentTime = 0; await sleep(500);
      const unc = (() => { stopSources(); startSources(v.currentTime); return true; })();
      void unc;
      // measure uncorrected drift: temporarily disable resync by recording raw each 250ms
      const raw: number[] = [];
      for (let i = 0; i < 90; i++) { await sleep(250); raw.push((audioPos() - v.currentTime) * 1000); if (v.ended) break; }
      const q1 = v.getVideoPlaybackQuality();
      r.seekDriftMsAfter700ms = seekDrift;
      r.longRun = { samples: raw.length, minMs: Math.round(Math.min(...raw)), maxMs: Math.round(Math.max(...raw)),
        endMs: Math.round(raw[raw.length - 1]) };
      r.watchdogMaxDriftMs = Math.round(maxDrift * 1000);
      r.frames = { total: q1.totalVideoFrames, dropped: q1.droppedVideoFrames, droppedDuringSeekPhase: q0.droppedVideoFrames };
      pauseAll();
    } catch (e) { r.error = String(e); }
    results[kind] = r;
  }
  await invoke("report", { json: JSON.stringify(results, null, 2), quit: true });
}

invoke<boolean>("autotest").then(a => { if (a) autotest(); else caps().then(c => log(JSON.stringify(c))); });
