<script module lang="ts">
  const thumbs = new Map<string, string>(); // so that cards coming back show their picture at once
</script>

<script lang="ts">
  import { convertFileSrc } from "@tauri-apps/api/core";
  import Icon from "./Icon.svelte";
  import { thumbnail, type Clip } from "./api";
  import { trimOf, hoverWholeClip, type Trim } from "./trim";

  let { c, ontoggle, ondelete, oncontext, onopen, selecting = false, selected = false, onclick }: { selecting?: boolean; selected?: boolean; onclick?: (e: MouseEvent) => void; c: Clip; ontoggle: () => void; ondelete: () => void; oncontext: (e: MouseEvent) => void; onopen: () => void } = $props();

  let el = $state<HTMLElement | null>(null);
  // svelte-ignore state_referenced_locally
  const thumbKey = `${c.name}|${c.mtime_ms}`;
  let thumb = $state(thumbs.get(thumbKey) ?? "");
  let preview = $state(false);
  let range = $state<Trim | null>(null); // what the preview is limited to
  // Read when the card is built: the library is rebuilt on the way back from the editor.
  const trim = $derived(trimOf(c.name, c.duration_s));
  let timer: ReturnType<typeof setTimeout> | undefined;

  // Lazy thumbnail: only when the card scrolls into view.
  $effect(() => {
    if (!el || thumb) return;
    const io = new IntersectionObserver((e) => {
      if (!e[0].isIntersecting) return;
      io.disconnect();
      thumbnail(c.name).then((p) => thumbs.set(thumbKey, (thumb = convertFileSrc(p)))).catch(() => {});
    }, { rootMargin: "200px" });
    io.observe(el);
    return () => io.disconnect();
  });

  const counts = $derived.by(() => {
    const m: Record<string, number> = {};
    for (const k of c.markers) m[k.kind] = (m[k.kind] ?? 0) + 1;
    return m;
  });
  const BADGES: [string, string][] = [["kill", "kill"], ["headshot", "headshot"], ["multikill", "multikill"], ["ace", "multikill"], ["death", "death"], ["victory", "flag"]];
  const mmss = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
  const mb = (b: number) => (b >= 1073741824 ? `${(b / 1073741824).toFixed(1)} GB` : `${Math.round(b / 1048576)} MB`);
  function when(ms: number) {
    const d = new Date(ms), n = new Date();
    const t = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
    const day = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
    const diff = Math.round((day(n) - day(d)) / 86400000);
    if (diff === 0) return `Today ${t}`;
    if (diff === 1) return `Yesterday ${t}`;
    return `${d.toLocaleDateString([], { month: "short", day: "numeric" })} ${t}`;
  }
  const abbr = $derived(c.game.length <= 4 ? c.game.toUpperCase() : c.game.slice(0, 3).toUpperCase());
  function click(e: MouseEvent) {
    if (selecting || e.ctrlKey || e.metaKey || e.shiftKey) onclick?.(e);
    else onopen();
  }
  function enter() { timer = setTimeout(() => { range = hoverWholeClip() ? null : trim; preview = true; }, 350); }
  // Loops the preview over In..Out.
  function within(v: HTMLVideoElement, r: Trim | null) {
    if (!r) return;
    let raf = 0;
    const start = () => (v.currentTime = r.inS);
    const watch = () => {
      if (!v.seeking && (v.ended || v.currentTime >= r.outS)) { start(); v.play().catch(() => {}); }
      raf = requestAnimationFrame(watch);
    };
    v.addEventListener("loadedmetadata", start);
    watch();
    return { destroy() { cancelAnimationFrame(raf); v.removeEventListener("loadedmetadata", start); } };
  }
  function leave() { clearTimeout(timer); preview = false; }
  function key(e: KeyboardEvent) {
    if (e.key === "Enter") { e.preventDefault(); onopen(); }
    else if (e.key === "Delete") { e.preventDefault(); e.stopPropagation(); ondelete(); }
    else if (e.key === " " && onclick) { e.preventDefault(); onclick(new MouseEvent("click", { ctrlKey: true })); }
    else if (e.key === "ContextMenu") { oncontext(new MouseEvent("contextmenu", { clientX: el!.getBoundingClientRect().left + 20, clientY: el!.getBoundingClientRect().top + 20 })); }
  }
</script>

<div class="clip" class:sel={selected} class:selmode={selecting} bind:this={el} onclick={click} role="button" tabindex="0" onmouseenter={enter} onmouseleave={leave} oncontextmenu={oncontext} onkeydown={key}>
  <div class="thumb">
    {#if thumb}<img class="art" src={thumb} alt="" style="object-fit:cover" draggable="false" />{:else}<div class="skel art"></div>{/if}
    {#if preview}<!-- svelte-ignore a11y_media_has_caption --><video class="art" src={convertFileSrc(c.path)} use:within={range} muted autoplay loop={!range} playsinline style="object-fit:cover"></video>{/if}
    <div class="shade"></div>
    <span class="ck" class:on={selected} class:vis={selecting} aria-hidden="true">{#if selected}<Icon n="check" size={13} />{/if}</span>
    <span class="gi">{abbr}</span>
    <button class="fav {c.favorite ? 'on' : ''}" title="Favorite" onclick={(e) => { e.stopPropagation(); ontoggle(); }} style="border:0"><Icon n="star" size={14} /></button>
    <div class="evs">
      {#each BADGES as [kind, icon]}
        {#if counts[kind]}<span class="ev {icon}"><Icon n={icon} size={14} />{kind === "ace" ? "Ace" : counts[kind]}</span>{/if}
      {/each}
    </div>
    <span class="dur">{mmss(c.duration_s)}</span>
  </div>
  <div class="meta">
    <div class="ttl" title={c.name}>{c.game} · {when(c.mtime_ms)}</div>
    <div class="when">
      {#if c.auto}<span class="tag"><Icon n="bolt-ring" size={12} />Auto</span>{/if}
      <span>{mb(c.size)}</span>
      {#if c.height}<span>· {c.height}p{Math.round(c.fps) || ""}</span>{/if}
      {#if trim}<span class="tag acc" title="Trimmed in the editor">Edited · {mmss(trim.outS - trim.inS)} of {mmss(c.duration_s)}</span>{/if}
    </div>
  </div>
</div>

<style>
  .clip:focus-visible { outline: 0; box-shadow: var(--glow-focus); border-color: var(--accent-line); }
  .clip :global(.thumb video.art) { position: absolute; inset: 0; }
  .clip:focus-visible :global(.fav) { opacity: 1; }
  .when { flex-wrap: wrap; row-gap: 4px; white-space: nowrap; }
  .ck { position: absolute; left: 8px; top: 8px; z-index: 3; width: 20px; height: 20px; border-radius: 6px; display: grid; place-items: center; border: 1.5px solid rgba(255,255,255,.7); background: rgba(10,12,18,.55); color: var(--accent-ink); opacity: 0; transition: opacity var(--dur-2); }
  .ck.vis, .clip:hover .ck { opacity: 1; }
  .ck.on { background: var(--accent-grad) border-box; background-origin: border-box; background-repeat: no-repeat; border-color: transparent; }
  :global(html[data-theme=frost]) .ck.on { background: linear-gradient(#fff,#D5DCEB) border-box; color: #0B0E16; }
  .clip.sel { border-color: var(--accent-line); box-shadow: 0 0 0 2px var(--accent-tint), 0 0 18px -4px var(--accent-glow); }
  .clip.selmode :global(.gi) { left: 36px; }
</style>
