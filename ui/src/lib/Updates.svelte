<script lang="ts">
  import Card from "./Card.svelte";
  import Toggle from "./Toggle.svelte";
  import { setUiSettings, type Effect, type Theme } from "./api";
  import { upd, checkForUpdate, installUpdate } from "./update.svelte";
  import NotesView from "./NotesView.svelte";
  import { between, sections } from "./changelog";
  import { whatsNew } from "./releaseNotes.svelte";
  let { fx, theme }: { fx: Effect; theme: Theme } = $props();
  const status = $derived(
    upd.busy === "checking" ? "Checking…"
    : upd.busy === "installing" ? (upd.percent === null ? "Downloading…" : upd.percent < 100 ? `Downloading… ${upd.percent}%` : "Installing…")
    : upd.version ? `Version ${upd.version} is available`
    : upd.checked ? "Streak is up to date"
    : "Not checked yet",
  );
  // Only the sections newer than this version; notes without version headings are shown as they are.
  const news = $derived.by(() => {
    const all = sections(upd.notes ?? "");
    return all.length ? between(all, __APP_VERSION__, null).map((s) => s.text).join("\n\n") : (upd.notes ?? "");
  });
  async function setAuto(on: boolean) {
    upd.auto = on;
    try { await setUiSettings({ window_effect: fx, theme, auto_update_check: on }); } catch { /* ignore */ }
  }
</script>
<Card title="Updates" tight>
  <div class="row-set"><div class="tx"><b>Streak {__APP_VERSION__}</b><span aria-live="polite">{status}</span></div><div class="seg"><button onclick={() => (whatsNew.reopened = true)}>What's new</button><button disabled={upd.busy !== ""} onclick={() => checkForUpdate()}>Check for updates</button></div></div>
  {#if upd.version}
    <div class="row-set"><div class="tx"><b>Install {upd.version}</b><span>Installing restarts Streak and clears the replay buffer.</span></div><button class="btn primary" disabled={upd.busy !== ""} onclick={installUpdate}>Install and restart</button></div>
    {#if news}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div role="region" aria-label="What's new" tabindex="0" style="max-height:200px;overflow-y:auto;margin-bottom:10px;padding-right:6px"><div class="lbl" style="margin-bottom:6px">What's new</div><NotesView text={news} /></div>
    {:else}
      <div class="sub" style="margin-bottom:10px">No release notes are available for this update.</div>
    {/if}
  {/if}
  {#if upd.busy === "installing"}<progress style="width:100%;margin-bottom:10px" max="100" value={upd.percent ?? undefined}></progress>{/if}
  {#if upd.error}<div class="note warn" role="alert" style="margin-bottom:10px"><span>{upd.error}</span></div>{/if}
  <div class="row-set"><div class="tx"><b>Check for updates automatically</b><span>Looks for a new version on GitHub when this window opens. Nothing is installed without your click.</span></div><Toggle checked={upd.auto} onchange={setAuto} label="Check for updates automatically" /></div>
</Card>
