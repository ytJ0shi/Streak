<script lang="ts">
  import { st, isDirty, save, discard, refreshEstimate } from "../lib/state.svelte";
  import Capture from "./Capture.svelte";
  import Replay from "./Replay.svelte";
  import Audio from "./Audio.svelte";
  import Hotkeys from "./Hotkeys.svelte";
  import Games from "./Games.svelte";
  import General from "./General.svelte";
  import type { Effect } from "../lib/api";

  let { section, fx = $bindable() }: { section: string; fx: Effect } = $props();
  const dirty = $derived(isDirty());
  // Re-estimate whenever any config value changes.
  $effect(() => { JSON.stringify(st.cfg); st.monitors; refreshEstimate(); });
</script>

{#if st.loadError}
  <div class="note warn"><span>Could not load config: {st.loadError}</span></div>
{:else if st.cfg}
  <div class="page">
    {#if section === "capture"}<Capture />
    {:else if section === "replay"}<Replay />
    {:else if section === "audio"}<Audio />
    {:else if section === "hotkeys"}<Hotkeys />
    {:else if section === "games"}<Games />
    {:else}<General bind:fx />{/if}

    {#if dirty || st.saveError || st.notRunningNote}
      <div class="glass md savebar">
        {#if st.saveError}<span class="err" style="flex:1">{st.saveError}</span>
        {:else if dirty}<span class="dot warn"></span><span class="t2" style="flex:1">Unsaved changes</span>
        {:else}<span class="sub" style="flex:1">Saved. The recorder is not running; changes apply when it starts.</span>{/if}
        {#if dirty}
          <button class="btn ghost" onclick={discard}>Discard</button>
          <button class="btn primary" onclick={save} disabled={st.saving}>{st.saving ? "Saving…" : "Save changes"}</button>
        {:else}
          <button class="btn ghost" onclick={() => (st.notRunningNote = false)}>Dismiss</button>
        {/if}
      </div>
    {/if}
  </div>
{:else}
  <div class="sub" style="padding:12px">Loading…</div>
{/if}
