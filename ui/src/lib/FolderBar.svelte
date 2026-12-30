<script lang="ts">
  import Icon from "./Icon.svelte";
  import type { Weapon } from "./weapons";

  // `view` is "" (all clips), "f:<folder name>" or "w:<weapon id>".
  let { view = $bindable(), folders, weapons, onnew, onexport, onfoldermenu }: {
    view: string;
    folders: { name: string; count: number }[];
    weapons: Weapon[];
    onnew: () => void;
    onexport: (name: string) => void;
    onfoldermenu: (e: MouseEvent, name: string) => void;
  } = $props();
  const selected = $derived(folders.find((f) => view === `f:${f.name}`));
</script>

<div class="bar">
  <button class="chip {view === '' ? 'on' : ''}" onclick={() => (view = "")}>All clips</button>
  {#each folders as f (f.name)}
    <button class="chip {view === `f:${f.name}` ? 'on' : ''}" title="Right-click to rename or delete" onclick={() => (view = `f:${f.name}`)} oncontextmenu={(e) => onfoldermenu(e, f.name)}>
      <Icon n="folder" size={14} />{f.name}<span class="ct">{f.count}</span>
    </button>
  {/each}
  <button class="chip" onclick={onnew}><Icon n="plus" size={14} />New folder</button>
  {#if selected}<button class="chip" title="Export every clip in this folder" disabled={!selected.count} onclick={() => onexport(selected.name)}><Icon n="export" size={14} />Export folder</button>{/if}
  {#if weapons.length}
    <span class="sub lbl2">Weapons</span>
    {#each weapons as w (w.id)}
      <button class="chip {view === `w:${w.id}` ? 'on' : ''}" onclick={() => (view = `w:${w.id}`)}>{w.label}<span class="ct">{w.count}</span></button>
    {/each}
  {/if}
</div>

<style>
  .bar { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: 6px; max-height: 70px; overflow-y: auto; padding: 0 4px; }
  .chip:disabled { opacity: 0.4; }
  .lbl2 { margin-left: 10px; padding-left: 12px; border-left: 1px solid var(--line-2); line-height: 20px; }
</style>
