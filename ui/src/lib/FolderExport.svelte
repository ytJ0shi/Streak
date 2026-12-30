<script lang="ts">
  import { onDestroy } from "svelte";
  import Icon from "./Icon.svelte";
  import Toggle from "./Toggle.svelte";
  import { trimOf } from "./trim";
  import { folderExportStart, exportCancel, onFolderExport, revealPath, type Clip, type FolderExportEvent, type Preset } from "./api";

  // Unlike the other dialogs this one handles Escape itself: it may only close while nothing runs.
  let { folder, clips, onclose }: { folder: string; clips: Clip[]; onclose: () => void } = $props();

  const PRESETS: { id: Preset; title: string; sub: string }[] = [
    { id: "discord", title: "Discord (≤20 MB)", sub: "Re-encoded to fit the free upload limit" },
    { id: "discordNitro", title: "Discord Nitro Basic (≤50 MB)", sub: "Higher quality, 50 MB limit" },
    { id: "youtube", title: "YouTube", sub: "High bitrate, best quality" },
    { id: "original", title: "Original (lossless cut, keeps tracks)", sub: "No re-encode; audio tracks stay separate" },
  ];
  const KEY = "folderExport";
  type Done = Extract<FolderExportEvent, { type: "done" }>;
  type Running = Extract<FolderExportEvent, { type: "progress" }>;

  function saved(): { preset: Preset; markers: boolean } {
    try {
      const s = JSON.parse(localStorage.getItem(KEY) ?? "null");
      return { preset: PRESETS.some((p) => p.id === s?.preset) ? s.preset : "original", markers: s?.markers !== false };
    } catch { return { preset: "original", markers: true }; }
  }
  const initial = saved();
  let preset = $state<Preset>(initial.preset);
  let markers = $state(initial.markers);
  $effect(() => {
    try { localStorage.setItem(KEY, JSON.stringify({ preset, markers })); } catch { /* quota */ }
  });

  let trims = $derived(clips.map((c) => trimOf(c.name, c.duration_s)));
  let trimmed = $derived(trims.filter(Boolean).length);
  let seconds = $derived(clips.reduce((n, c, i) => { const t = trims[i]; return n + (t ? t.outS - t.inS : c.duration_s); }, 0));
  const length = (s: number) => `${Math.floor(Math.round(s) / 60)}:${String(Math.round(s) % 60).padStart(2, "0")}`;

  /** The overlay choice made in the editor, if any. */
  function overlayOf(name: string): { overlay?: boolean; overlaySize?: number } {
    try {
      const s = JSON.parse(localStorage.getItem(`editor:${name}`) ?? "null");
      return {
        overlay: typeof s?.overlay === "boolean" ? s.overlay : undefined,
        overlaySize: Number.isFinite(s?.overlaySize) ? s.overlaySize : undefined,
      };
    } catch { return {}; }
  }

  let phase = $state<"setup" | "running" | "done">("setup");
  let jobId: string | null = null;
  let progress = $state<Running | null>(null);
  let result = $state<Done | null>(null);
  let error = $state("");
  let cancelling = $state(false);

  onDestroy(onFolderExport((e) => {
    // Events may arrive before `folderExportStart` has returned the id.
    if (phase !== "running" || (jobId && e.jobId !== jobId)) return;
    jobId = e.jobId;
    if (e.type === "progress") progress = e;
    else { result = e; phase = "done"; }
  }));

  async function start() {
    if (phase !== "setup" || !clips.length) return;
    phase = "running"; jobId = null; progress = null; error = ""; cancelling = false;
    try {
      const list = clips.map((c, i) => ({ name: c.name, ...trims[i], ...overlayOf(c.name) }));
      const id = await folderExportStart({ folder, clips: list, preset, markers });
      jobId ??= id;
      if (cancelling) await exportCancel(id);
    } catch (e) { error = String(e); phase = "setup"; }
  }
  function cancel() {
    cancelling = true;
    if (jobId) exportCancel(jobId).catch((e) => (error = String(e)));
  }
  const close = () => { if (phase !== "running") onclose(); };
  function onkey(e: KeyboardEvent) {
    if (e.key === "Escape") { e.preventDefault(); close(); }
  }
  // `autofocus` does nothing here: the button that opened the dialog still has the focus.
  const focus = (el: HTMLElement) => el.focus();
</script>

<svelte:window onkeydown={onkey} />

<div class="scrim" role="presentation" onclick={close}>
  <div class="glass strong dlg" role="dialog" aria-modal="true" aria-label="Export folder" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <h2 class="h2" style="word-break:break-word">Export "{folder}"</h2>
    {#if phase === "setup"}
      <div class="sub" style="margin:6px 0 12px">{clips.length} {clips.length === 1 ? "clip" : "clips"} · {length(seconds)} total · {trimmed} trimmed</div>
      <div class="col" style="gap:7px">
        {#each PRESETS as p}
          <button class="opt {preset === p.id ? 'on' : ''}" aria-pressed={preset === p.id} onclick={() => (preset = p.id)} style="text-align:left;font:inherit;color:inherit">
            <span class="rd"></span><span style="flex:1"><b>{p.title}</b><span class="s">{p.sub}</span></span>
          </button>
        {/each}
      </div>
      <div class="row" style="gap:12px;margin:14px 0 10px">
        <span style="flex:1;font-size:13px">Kill markers as JSON files<span class="sub" style="display:block;font-size:11.5px">One .json next to each clip, for scripts and AI tools</span></span>
        <Toggle bind:checked={markers} label="Kill markers as JSON files" />
      </div>
      {#if preset === "original"}<div class="note" style="margin-bottom:6px"><Icon n="info" size={14} /><span>Can start up to 2 seconds before your In point</span></div>{/if}
      <div class="note"><Icon n="info" size={14} /><span>Always exports at normal speed with all audio tracks</span></div>
      {#if error}<div class="note warn" style="margin-top:8px"><span>{error}</span></div>{/if}
      <div class="row buttons">
        <button class="btn" onclick={onclose}>Cancel</button>
        <button class="btn primary" use:focus disabled={!clips.length} onclick={start}><Icon n="export" size={15} />Export</button>
      </div>
    {:else if phase === "running"}
      {@const p = progress?.progress ?? 0}
      <div class="row" style="justify-content:space-between;font-size:12.5px;margin:12px 0 5px">
        <span>Clip {progress?.index ?? 1} of {progress?.total ?? clips.length} · {Math.round(p * 100)}%</span>
        <span class="sub">{progress && progress.etaS > 0 ? `~${Math.ceil(progress.etaS)} s left` : ""}</span>
      </div>
      <div class="meter" style="--p:{p * 100}%"><i></i></div>
      <div class="sub name">{progress?.name ?? ""}</div>
      {#if error}<div class="note warn" style="margin-top:8px"><span>{error}</span></div>{/if}
      <div class="row buttons">
        <button class="btn" use:focus disabled={cancelling} onclick={cancel}><Icon n="close" size={15} />{cancelling ? "Cancelling…" : "Cancel"}</button>
      </div>
    {:else if result}
      <div class="row" style="gap:8px;margin:12px 0 6px">
        <span class="tag" class:ok={!result.cancelled && !result.failed.length}>{result.cancelled ? "Cancelled" : result.failed.length ? "Finished with errors" : "Done"}</span>
        <span>{result.exported} of {clips.length} clips exported</span>
      </div>
      {#if result.exported}<div class="sub name">{result.path}</div>{/if}
      {#if result.failed.length}
        <div class="failed">
          {#each result.failed as f}
            <div class="note warn"><span><b>{f.name}</b><br />{f.message}</span></div>
          {/each}
        </div>
      {/if}
      <div class="row buttons">
        {#if result.exported}
          {@const path = result.path}
          <button class="btn" onclick={() => revealPath(path).catch((e) => (error = String(e)))}><Icon n="folder" size={15} />Show in folder</button>
        {/if}
        <button class="btn primary" use:focus onclick={onclose}>Close</button>
      </div>
      {#if error}<div class="note warn" style="margin-top:8px"><span>{error}</span></div>{/if}
    {/if}
  </div>
</div>

<style>
  .scrim { position: fixed; inset: 0; z-index: 60; display: grid; place-items: center; background: rgba(5, 6, 12, 0.55); }
  .dlg { width: 400px; max-height: calc(100vh - 40px); overflow-y: auto; padding: 18px 20px; border-radius: 16px; }
  .buttons { gap: 8px; justify-content: flex-end; margin-top: 14px; }
  .name { margin-top: 6px; word-break: break-all; }
  .failed { display: flex; flex-direction: column; gap: 6px; max-height: 180px; overflow-y: auto; margin-top: 8px; word-break: break-word; }
</style>
