<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import Icon from "../lib/Icon.svelte";
  import ClipCard from "../lib/ClipCard.svelte";
  import FolderBar from "../lib/FolderBar.svelte";
  import FolderDialog, { type FolderDialogState } from "../lib/FolderDialog.svelte";
  import { weaponFolders } from "../lib/weapons";
  import { listClips, setFavorite, deleteClip, revealClip, openClipsFolder, storageUsage, listFolders, setInFolder, type Clip, type Folder, type StorageUsage } from "../lib/api";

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
  let folders = $state<Folder[]>([]);
  let view = $state(""); // "" = all clips, "f:<folder name>" or "w:<weapon id>"
  let folderMenu = $state<{ x: number; y: number; name: string } | null>(null);
  let dlg = $state<FolderDialogState | null>(null);
  let focusBack: HTMLElement | null = null;
  let confirm = $state<Clip[]>([]);
  let sel = $state(new Set<string>());
  let selectMode = $state(false);
  let anchor = "";
  const selecting = $derived(selectMode || sel.size > 0);
  function clickCard(e: MouseEvent, c: Clip) {
    if (!(selecting || e.ctrlKey || e.metaKey || e.shiftKey)) return;
    const n = new Set(sel);
    if (e.shiftKey && anchor) {
      const a = shown.findIndex((x) => x.name === anchor), b = shown.findIndex((x) => x.name === c.name);
      if (a >= 0 && b >= 0) for (let i = Math.min(a, b); i <= Math.max(a, b); i++) n.add(shown[i].name);
    } else {
      n.has(c.name) ? n.delete(c.name) : n.add(c.name);
      anchor = c.name;
    }
    sel = n;
  }
  const clearSel = () => { sel = new Set(); selectMode = false; anchor = ""; };
  const selClips = () => clips.filter((c) => sel.has(c.name));
  // A clip that is part of a multi-selection acts for the whole selection.
  const targets = (c: Clip) => (sel.has(c.name) && sel.size > 1 ? selClips() : [c]);
  const askDelete = (c: Clip) => (confirm = targets(c));
  function openDialog(d: FolderDialogState) {
    focusBack = document.activeElement as HTMLElement | null;
    error = "";
    dlg = d;
  }
  function closeDialog() {
    dlg = null;
    tick().then(() => focusBack?.focus());
  }
  async function runFolders(op: () => Promise<Folder[]>, then?: (list: Folder[]) => void) {
    try {
      folders = await op();
      then?.(folders); // same tick as the new list, so a renamed view does not count as vanished
      error = "";
      return folders;
    } catch (e) { error = String(e); return null; }
  }
  const removeFromView = (list: Clip[]) => runFolders(() => setInFolder(view.slice(2), list.map((c) => c.name), false));
  async function favSel() {
    const list = selClips();
    const on = !list.every((c) => c.favorite);
    for (const c of list) if (c.favorite !== on) { c.favorite = on; try { await setFavorite(c.name, on); } catch (e) { c.favorite = !on; error = String(e); } }
  }
  function onkey(e: KeyboardEvent) {
    if (dlg || confirm.length) {
      if (e.key === "Escape") { if (dlg) closeDialog(); confirm = []; }
      return;
    }
    if (e.key === "Escape" && (menu || folderMenu)) { menu = folderMenu = null; return; }
    const t = e.target as HTMLElement | null;
    if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA")) return;
    if (e.key === "Escape" && selecting) { clearSel(); }
    else if (e.key === "Delete" && sel.size) { e.preventDefault(); confirm = selClips(); }
    else if ((e.key === "a" || e.key === "A") && e.ctrlKey && selecting) { e.preventDefault(); sel = new Set(shown.map((c) => c.name)); }
  }

  const games = $derived(["All", ...Array.from(new Set(clips.map((c) => c.game))).sort()]);
  const weapons = $derived(weaponFolders(clips));
  const folder = $derived(view.startsWith("f:") ? folders.find((f) => f.name === view.slice(2)) : undefined);
  const folderChips = $derived.by(() => {
    const have = new Set(clips.map((c) => c.name));
    return folders.map((f) => ({ name: f.name, count: f.clips.filter((n) => have.has(n)).length }));
  });
  const inView = $derived.by(() => {
    if (folder) { const names = new Set(folder.clips); return clips.filter((c) => names.has(c.name)); }
    if (view.startsWith("w:")) { const id = view.slice(2); return clips.filter((c) => c.markers.some((m) => m.weapon === id)); }
    return clips;
  });
  const shown = $derived.by(() => {
    const s = q.trim().toLowerCase();
    return inView.filter((c) =>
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
      folders = await listFolders();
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
    const close = () => (menu = folderMenu = null);
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    return () => { un.then((f) => f()); document.removeEventListener("visibilitychange", vis); window.removeEventListener("click", close); window.removeEventListener("blur", close); };
  });
  $effect(() => { game; favOnly; evOnly; q; view; limit = 60; });
  // The selected folder or weapon may vanish (deleted, or its last clip is gone).
  $effect(() => {
    if ((view.startsWith("f:") && !folder) || (view.startsWith("w:") && !weapons.some((w) => w.id === view.slice(2)))) view = "";
  });
  // Never keep clips selected that the view no longer shows, so bulk actions cannot hit them.
  $effect(() => {
    view; inView;
    untrack(() => {
      const names = new Set(shown.map((c) => c.name));
      const kept = [...sel].filter((n) => names.has(n));
      if (kept.length < sel.size) sel = new Set(kept);
    });
  });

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
    const list = confirm; confirm = [];
    for (const c of list) {
      try { await deleteClip(c.name); clips = clips.filter((x) => x.name !== c.name); sel.delete(c.name); } catch (e) { error = String(e); }
    }
    sel = new Set(sel);
    if (!sel.size) selectMode = false;
    try { usage = await storageUsage(); } catch { /* ignore */ }
  }
  const gb = (b: number) => (b / 1073741824).toFixed(b >= 10737418240 ? 0 : 1);
  const size = (b: number) => (b < 1073741824 ? `${Math.round(b / 1048576)} MB` : `${gb(b)} GB`);
  const pct = $derived.by(() => {
    if (!usage) return 0;
    const cap = usage.cleanup_enabled ? usage.cleanup_max_gb * 1073741824 : usage.used_bytes + usage.free_bytes;
    return cap > 0 ? Math.min(100, (usage.used_bytes / cap) * 100) : 0;
  });
</script>

<svelte:window onkeydown={onkey} />
<div class="col" style="flex:1;min-height:0;gap:12px" inert={!!dlg || confirm.length > 0}>
  <div class="row" style="gap:10px;flex-wrap:wrap;padding:0 4px">
    <div class="field" style="width:240px"><Icon n="search" size={16} /><input placeholder="Search clips" bind:value={q} /></div>
    <div class="row" style="gap:6px;flex-wrap:wrap">
      {#each games as g}<button class="chip {game === g ? 'on' : ''}" onclick={() => (game = g)}>{g}</button>{/each}
    </div>
    <div style="flex:1"></div>
    <button class="chip {selecting ? 'on' : ''}" onclick={() => (selecting ? clearSel() : (selectMode = true))}><Icon n="check" size={14} />Select</button>
    <button class="chip {evOnly ? 'on' : ''}" onclick={() => (evOnly = !evOnly)}><Icon n="kill" size={14} />Has events</button>
    <button class="chip {favOnly ? 'on' : ''}" onclick={() => (favOnly = !favOnly)}><Icon n="star" size={14} />Favorites</button>
    <button class="btn sm ghost" onclick={() => openClipsFolder()}><Icon n="folder" size={14} />Open folder</button>
  </div>

  {#if clips.length}
    <FolderBar bind:view folders={folderChips} {weapons} onnew={() => openDialog({ type: "new" })}
      onfoldermenu={(e: MouseEvent, name: string) => { e.preventDefault(); e.stopPropagation(); menu = null; folderMenu = { x: Math.min(e.clientX, innerWidth - 200), y: Math.min(e.clientY, innerHeight - 100), name }; }} />
  {/if}

  {#if selecting}
    <div class="glass md row" style="gap:10px;padding:8px 14px;flex-wrap:wrap">
      <b>{sel.size} selected</b>
      <button class="btn sm ghost" onclick={() => (sel = sel.size === shown.length ? new Set() : new Set(shown.map((c) => c.name)))}>{sel.size === shown.length && shown.length ? "Select none" : "Select all"}</button>
      <div style="flex:1"></div>
      <button class="btn sm" disabled={!sel.size} onclick={favSel}><Icon n="star" size={14} />Favorite</button>
      <button class="btn sm" disabled={!sel.size} onclick={() => openDialog({ type: "add", names: selClips().map((c) => c.name) })}><Icon n="folder" size={14} />Add to folder</button>
      {#if folder}<button class="btn sm" disabled={!sel.size} onclick={() => removeFromView(selClips())}><Icon n="minus" size={14} />Remove from folder</button>{/if}
      <button class="btn sm danger" disabled={!sel.size} onclick={() => (confirm = selClips())}><Icon n="trash" size={14} />Delete</button>
      <button class="btn sm ghost" onclick={clearSel}>Done</button>
    </div>
  {/if}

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
        <div class="sub" style="padding:40px;text-align:center">{folder && !inView.length ? "This folder is empty. Right-click a clip in All clips and choose Add to folder." : "No clips match the filters."}</div>
      {:else}
        <div class="cgrid">
          {#each visible as c (c.name)}
            <ClipCard {c} {selecting} selected={sel.has(c.name)} onclick={(e: MouseEvent) => clickCard(e, c)}
              onopen={() => onedit(c.name)}
              ontoggle={() => toggleFav(c)}
              ondelete={() => askDelete(c)}
              oncontext={(e: MouseEvent) => { e.preventDefault(); e.stopPropagation(); folderMenu = null; menu = { x: Math.min(e.clientX, innerWidth - 200), y: Math.min(e.clientY, innerHeight - 240), clip: c }; }} />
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
    <button onclick={() => openDialog({ type: "add", names: targets(m.clip).map((c) => c.name) })}><Icon n="plus" size={15} />Add to folder</button>
    {#if folder}<button onclick={() => removeFromView(targets(m.clip))}><Icon n="minus" size={15} />Remove from folder</button>{/if}
    <div class="sep"></div>
    <button class="del" onclick={() => askDelete(m.clip)}><Icon n="trash" size={15} />Delete</button>
  </div>
{/if}

{#if folderMenu}
  {@const m = folderMenu}
  <div class="ctx glass strong" style="left:{m.x}px;top:{m.y}px" role="menu" tabindex="-1">
    <button onclick={() => openDialog({ type: "rename", folder: m.name })}><Icon n="folder" size={15} />Rename folder</button>
    <button class="del" onclick={() => openDialog({ type: "delete", folder: m.name })}><Icon n="trash" size={15} />Delete folder</button>
  </div>
{/if}

{#if dlg}
  <FolderDialog {dlg} {folders} {error} run={runFolders} onclose={closeDialog}
    onrenamed={(from: string, to: string) => { if (view === `f:${from}`) view = `f:${to}`; }} />
{/if}

{#if confirm.length}
  {@const c = confirm}
  <div class="scrim" role="presentation" onclick={() => (confirm = [])}>
    <div class="glass strong dlg" role="dialog" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <h2 class="h2">Delete {c.length > 1 ? `${c.length} clips` : "this clip"}?</h2>
      <div class="sub" style="margin:6px 0 16px;word-break:break-all">{c.length > 1 ? `${c.length} clips move` : `${c[0].name} moves`} to the Recycle Bin.</div>
      <div class="row" style="gap:8px;justify-content:flex-end">
        <button class="btn" onclick={() => (confirm = [])}>Cancel</button>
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
