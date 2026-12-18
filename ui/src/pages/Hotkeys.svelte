<script lang="ts">
  import { onDestroy } from "svelte";
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Icon from "../lib/Icon.svelte";
  import { st } from "../lib/state.svelte";
  import { keyName, modifiers, isModifierCode } from "../lib/hotkey";
  const cfg = $derived(st.cfg!);
  let recording = $state(false);
  let held = $state<string[]>([]);
  const parts = $derived(cfg.hotkey_save.split("+").filter(Boolean));

  function onKey(e: KeyboardEvent) {
    if (!recording) return;
    e.preventDefault(); e.stopPropagation();
    if (e.code === "Escape") { stop(); return; }
    held = modifiers(e);
    if (isModifierCode(e.code)) return;
    if (e.code === "Backspace" || e.code === "Delete") { stop(); return; }
    const k = keyName(e.code);
    if (!k) return;
    cfg.hotkey_save = [...modifiers(e), k].join("+");
    stop();
  }
  function onUp(e: KeyboardEvent) { if (recording) held = modifiers(e); }
  function start() { held = []; recording = true; }
  function stop() { recording = false; held = []; }
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("keyup", onUp, true);
  onDestroy(() => { window.removeEventListener("keydown", onKey, true); window.removeEventListener("keyup", onUp, true); });
</script>
<Head title="Hotkeys" sub="Click Change, then press the combination you want." />
<section class="glass md card" style="padding-top:6px;padding-bottom:6px">
  <div class="row-set" style="padding:14px 0">
    <span class="tico" style="width:36px;height:36px"><Icon n="save" /></span>
    <div class="tx"><b>Save clip</b><span>Saves the last {Math.floor(cfg.buffer_seconds / 60)}:{String(cfg.buffer_seconds % 60).padStart(2, "0")} as a clip</span></div>
    {#if recording}
      <div class="rec-field">{#each held as h}<span class="kbd">{h}</span><span class="t3">+</span>{/each}<span class="t3" style="font-size:12.5px">{held.length ? "press the last key…" : "press a key combination…"}</span></div>
      <button class="btn sm ghost" onclick={stop}>Cancel</button>
    {:else}
      <span class="row" style="gap:5px">{#each parts as p}<span class="kbd">{p}</span>{/each}</span>
      <button class="btn sm" onclick={start}><Icon n="keyboard" size={14} />Change</button>
    {/if}
  </div>
</section>
<div class="note"><Icon n="info" /><div>Hotkeys work globally, also in fullscreen games. Use up to four modifiers (<span class="mono">Ctrl, Alt, Shift, Win</span>) plus one key. Press <span class="kbd sm">Esc</span> to cancel. Streak never logs keystrokes; keys are only read inside this window while you record a hotkey.</div></div>
