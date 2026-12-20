<script lang="ts">
  import Icon from "./lib/Icon.svelte";
  import { st, refreshStatus } from "./lib/state.svelte";
  import { ipc, startRecorder } from "./lib/api";
  let busy = $state(false);
  let msg = $state("");
  const mmss = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;

  async function saveClip() {
    busy = true; msg = "";
    try { const r = await ipc({ type: "save_clip" }); if (r.type === "error") msg = r.message; } catch (e) { msg = String(e); }
    busy = false; refreshStatus();
  }
  async function togglePause() {
    if (!st.status) return;
    try { await ipc({ type: "set_paused", paused: !st.status.paused }); } catch (e) { msg = String(e); }
    refreshStatus();
  }
  async function start() {
    msg = "";
    try { await startRecorder(); setTimeout(refreshStatus, 1500); setTimeout(refreshStatus, 3500); } catch (e) { msg = String(e); }
  }
  const s = $derived(st.status);
  const FN: Record<string, string> = { waiting: "Waiting for match", in_match: "In match", won: "Victory", dead: "Eliminated" };
  const fn = $derived(s?.game === "Fortnite" ? FN[s.fortnite_state ?? ""] : undefined);
</script>
<div class="glass md strip">
  {#if s}
    <span class="dot {s.paused || s.state === 'recovering' ? 'warn' : 'rec'}"></span>
    <div class="m"><b>{s.paused ? "Paused" : s.state === "recovering" ? "Recovering…" : "Recording"}</b><span>{s.game ?? "Desktop"}{fn ? ` · ${fn}` : ""} · {s.width}×{s.height} @ {s.fps}</span></div>
    <div class="m" style="min-width:110px"><b>{mmss(s.buffer_filled_s)} / {mmss(s.buffer_max_s)}</b><span>Buffer</span></div>
    <div style="width:90px"><div class="meter" style="--p:{Math.min(100, (s.buffer_filled_s / Math.max(1, s.buffer_max_s)) * 100)}%"><i></i></div></div>
    <div class="m"><b>{s.backend === "ram" ? "RAM" : "SSD"} · {s.backend === "ram" ? s.buffer_ram_mb : s.buffer_disk_mb} MB</b><span>Storage</span></div>
    <div class="m"><b>{s.cpu_percent.toFixed(1)} %</b><span>CPU</span></div>
    <div class="sp"></div>
    {#if msg}<span class="err">{msg}</span>{/if}
    <button class="btn" onclick={togglePause}><Icon n={s.paused ? "play" : "pause"} size={16} />{s.paused ? "Resume" : "Pause"}</button>
    <button class="btn primary" onclick={saveClip} disabled={busy}><Icon n="save" size={16} />Save clip</button>
  {:else}
    <span class="dot off"></span>
    <div class="m"><b>Recorder not running</b><span>Start streak.exe to record and save clips</span></div>
    <div class="sp"></div>
    {#if msg}<span class="err">{msg}</span>{/if}
    <button class="btn primary" onclick={start}><Icon n="power" size={16} />Start recorder</button>
  {/if}
</div>
