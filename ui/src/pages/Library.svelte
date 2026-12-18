<script lang="ts">
  import { onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import Icon from "../lib/Icon.svelte";
  import ClipCard from "../lib/ClipCard.svelte";
  import { listClips, setFavorite, deleteClip, revealClip, openClipsFolder, storageUsage, type Clip, type StorageUsage } from "../lib/api";

  let { onsettings, onedit }: { onsettings: () => void; onedit: (name: string) => void } = $props();

  let clips = $state<Clip[]>([]);
  let usage = $state<StorageUsage | null>(null);
  let loaded = $state(false);
  let error = $state("");
  let game = $state("All");
  let favOnly = $state(false);
  let evOnly = $state(false);
  let q = $state("");
  let limit = $state(60);
  let menu = $state<{ x: number; y: number; clip: Clip } | null>(null);
  let confirm = $state<Clip | null>(null);

  const games = $derived(["All", ...Array.from(new Set(clips.map((c) => c.game))).sort()]);
  const shown = $derived.by(() => {
    const s = q.trim().toLowerCase();
    return clips.filter((c) =>
      (game === "All" || c.game === game) &&
      (!favOnly || c.favorite) &&
      (!evOnly || c.markers.length > 0) &&
      (!s || c.name.toLowerCase().includes(s) || c.game.toLowerCase().includes(s)));
  });
  const visible = $derived(shown.slice(0, limit));

  async function refresh() {
    try {
      clips = await listClips();
      usage = await storageUsage();
      error = "";
    } catch (e) { error = String(e); }
    loaded = true;
  }
  onMount(() => {
    refresh();
    let pending = false;
    const un = listen("clips-changed", () => { if (document.hidden) pending = true; else refresh(); });
    const vis = () => { if (!document.hidden && pending) { pending = false; refresh(); } };
    document.addEventListener("visibilitychange", vis);
    const close = () => (menu = null);
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    return () => { un.then((f) => f()); document.removeEventListener("visibilitychange", vis); window.removeEventListener("click", close); window.removeEventListener("blur", close); };
  });
  $effect(() => { game; favOnly; evOnly; q; limit = 60; });

  let sentinel = $state<HTMLElement | null>(null);
  $effect(() => {
    if (!sentinel) return;
    const io = new IntersectionObserver((e) => { if (e[0].isIntersecting) limit += 60; }, { rootMargin: "400px" });
    io.observe(sentinel);
    return () => io.disconnect();
  });

  async function toggleFav(c: Clip) {
    c.favorite = !c.favorite;
    try { await setFavorite(c.name, c.favorite); } catch (e) { c.favorite = !c.favorite; error = String(e); }
  }
  async function doDelete() {
    const c = confirm; confirm = null;
    if (!c) return;
    try { await deleteClip(c.name); clips = clips.filter((x) => x.name !== c.name); usage = await storageUsage(); } catch (e) { error = String(e); }
  }
  const gb = (b: number) => (b / 1073741824).toFixed(b >= 10737418240 ? 0 : 1);
  const size = (b: number) => (b < 1073741824 ? `${Math.round(b / 1048576)} MB` : `${gb(b)} GB`);
  const pct = $derived.by(() => {
    if (!usage) return 0;
    const cap = usage.cleanup_enabled ? usage.cleanup_max_gb * 1073741824 : usage.used_bytes + usage.free_bytes;
    return cap > 0 ? Math.min(100, (usage.used_bytes / cap) * 100) : 0;
  });
</script>

<div class="col" style="flex:1;min-height:0;gap:12px">
  <div class="row" style="gap:10px;flex-wrap:wrap;padding:0 4px">
    <div class="field" style="width:240px"><Icon n="search" size={16} /><input placeholder="Search clips" bind:value={q} /></div>
    <div class="row" style="gap:6px;flex-wrap:wrap">
      {#each games as g}<button class="chip {game === g ? 'on' : ''}" onclick={() => (game = g)}>{g}</button>{/each}
    </div>
    <div style="flex:1"></div>
    <button class="chip {evOnly ? 'on' : ''}" onclick={() => (evOnly = !evOnly)}><Icon n="kill" size={14} />Has events</button>
    <button class="chip {favOnly ? 'on' : ''}" onclick={() => (favOnly = !favOnly)}><Icon n="star" size={14} />Favorites</button>
    <button class="btn sm ghost" onclick={() => openClipsFolder()}><Icon n="folder" size={14} />Open folder</button>
  </div>

  {#if error}<div class="note warn"><span>{error}</span></div>{/if}

  {#if loaded && clips.length === 0}
    <div class="glass md" style="flex:1;display:grid;place-items:center;text-align:center;padding:24px">
      <div>
        <div style="width:56px;height:56px;margin:0 auto 12px;border-radius:16px;display:grid;place-items:center;background:var(--s2);border:1px solid var(--line-2)"><Icon n="save" size={26} /></div>
        <h2 class="h1">No clips yet</h2>
        <div class="sub" style="margin:6px 0 14px">Press your save hotkey while Streak is buffering, or let auto clips catch your kills.</div>
        <button class="btn" onclick={() => openClipsFolder()}><Icon n="folder" size={15} />Open clips folder</button>
      </div>
    </div>
  {:else}
    <div class="page" style="padding-top:4px">
      {#if shown.length === 0 && loaded}
        <div class="sub" style="padding:40px;text-align:center">No clips match the filters.</div>
      {:else}
        <div class="cgrid">
          {#each visible as c (c.name)}
            <ClipCard {c}
              onopen={() => onedit(c.name)}
              ontoggle={() => toggleFav(c)}
              ondelete={() => (confirm = c)}
              oncontext={(e: MouseEvent) => { e.preventDefault(); e.stopPropagation(); menu = { x: Math.min(e.clientX, innerWidth - 200), y: Math.min(e.clientY, innerHeight - 170), clip: c }; }} />
          {/each}
        </div>
        {#if shown.length > limit}<div bind:this={sentinel} style="height:20px"></div>{/if}
      {/if}
    </div>
  {/if}

  {#if usage}
    <div class="glass md row" style="gap:16px;padding:10px 16px">
      <Icon n="hdd" size={18} />
      <div style="flex:1;min-width:0">
        <div class="row" style="justify-content:space-between;margin-bottom:5px;font-size:12.5px">
          <span><b>{size(usage.used_bytes)}</b> · {usage.clip_count} clip{usage.clip_count === 1 ? "" : "s"}</span>
          <span class="sub">{gb(usage.free_bytes)} GB free</span>
        </div>
        <div class="meter {pct > 90 ? 'warn' : ''}" style="--p:{pct}%"><i></i></div>
      </div>
      <div class="sub" style="text-align:right;min-width:170px">
        {#if usage.cleanup_enabled}Auto-cleanup at {usage.cleanup_max_gb} GB{:else}<button class="btn sm ghost" onclick={onsettings}>Auto-cleanup off · Settings</button>{/if}
      </div>
    </div>
  {/if}
</div>

{#if menu}
  {@const m = menu}
  <div class="ctx glass strong" style="left:{m.x}px;top:{m.y}px" role="menu" tabindex="-1">
    <button onclick={() => onedit(m.clip.name)}><Icon n="trim" size={15} />Open in editor</button>
    <button onclick={() => revealClip(m.clip.name)}><Icon n="folder" size={15} />Show in folder</button>
    <button onclick={() => toggleFav(m.clip)}><Icon n="star" size={15} />{m.clip.favorite ? "Remove favorite" : "Favorite"}</button>
    <div class="sep"></div>
    <button class="del" onclick={() => (confirm = m.clip)}><Icon n="trash" size={15} />Delete</button>
  </div>
{/if}

{#if confirm}
  {@const c = confirm}
  <div class="scrim" role="presentation" onclick={() => (confirm = null)} onkeydown={(e) => e.key === "Escape" && (confirm = null)}>
    <div class="glass strong dlg" role="dialog" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()}>
      <h2 class="h2">Delete this clip?</h2>
      <div class="sub" style="margin:6px 0 16px;word-break:break-all">{c.name} moves to the Recycle Bin.</div>
      <div class="row" style="gap:8px;justify-content:flex-end">
        <button class="btn" onclick={() => (confirm = null)}>Cancel</button>
        <!-- svelte-ignore a11y_autofocus -->
        <button class="btn danger" autofocus onclick={doDelete}><Icon n="trash" size={15} />Delete</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .cgrid { display: grid; grid-template-columns: repeat(auto-fill, minmax(236px, 1fr)); gap: 14px; padding: 2px 4px 4px 4px; }
  .ctx { position: fixed; z-index: 50; width: 190px; padding: 5px; border-radius: 12px; }
  .ctx button { display: flex; align-items: center; gap: 9px; width: 100%; height: 30px; padding: 0 10px; border: 0; border-radius: 8px; background: none; color: var(--t1); font-size: 12.5px; text-align: left; cursor: default; }
  .ctx button:hover:not(:disabled) { background: var(--s3); }
  .ctx button:disabled { opacity: 0.4; }
  .ctx .del { color: var(--danger); }
  .scrim { position: fixed; inset: 0; z-index: 60; display: grid; place-items: center; background: rgba(5, 6, 12, 0.55); }
  .dlg { width: 360px; padding: 18px 20px; border-radius: 16px; }
</style>
