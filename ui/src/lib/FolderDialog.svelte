<script module lang="ts">
  export type FolderDialogState =
    | { type: "add"; names: string[] }
    | { type: "new" }
    | { type: "rename"; folder: string }
    | { type: "delete"; folder: string };
</script>

<script lang="ts">
  import Icon from "./Icon.svelte";
  import { createFolder, renameFolder, deleteFolder, setInFolder, type Folder } from "./api";

  // Escape is handled by the page, which owns the open state.
  let { dlg, folders, error, run, onclose, onrenamed }: {
    dlg: FolderDialogState;
    folders: Folder[];
    error: string;
    run: (op: () => Promise<Folder[]>, then?: (list: Folder[]) => void) => Promise<Folder[] | null>;
    onclose: () => void;
    onrenamed: (from: string, to: string) => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  let name = $state(dlg.type === "rename" ? dlg.folder : "");
  let busy = false;
  // `autofocus` does nothing here: the button that opened the dialog still has the focus.
  const focus = (el: HTMLElement) => el.focus();

  function membership(f: Folder, names: string[]): "true" | "false" | "mixed" {
    const n = names.filter((x) => f.clips.includes(x)).length;
    return n === 0 ? "false" : n === names.length ? "true" : "mixed";
  }
  async function submit(e: SubmitEvent) {
    e.preventDefault();
    const d = dlg;
    if (busy || !name.trim()) return;
    busy = true;
    if (d.type === "rename") {
      const i = folders.findIndex((f) => f.name === d.folder);
      if (await run(() => renameFolder(d.folder, name), (l) => onrenamed(d.folder, l[i].name))) onclose();
    } else {
      // New folders are appended, so the created one is last.
      const list = await run(() => createFolder(name));
      if (list && d.type === "new") onclose();
      else if (list && d.type === "add") {
        const created = list[list.length - 1].name;
        if (await run(() => setInFolder(created, d.names, true))) name = "";
      }
    }
    busy = false;
  }
  async function remove(folder: string) {
    if (await run(() => deleteFolder(folder))) onclose();
  }
</script>

<div class="scrim" role="presentation" onclick={onclose}>
  <div class="glass strong dlg" role="dialog" aria-modal="true" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    {#if dlg.type === "delete"}
      {@const folder = dlg.folder}
      <h2 class="h2">Delete folder?</h2>
      <div class="sub" style="margin:6px 0 16px;word-break:break-word">The folder "{folder}" is removed. Its clips are kept.</div>
    {:else}
      <h2 class="h2">{dlg.type === "add" ? `Add ${dlg.names.length > 1 ? `${dlg.names.length} clips` : "clip"} to folder` : dlg.type === "new" ? "New folder" : "Rename folder"}</h2>
      {#if dlg.type === "add" && folders.length}
        {@const names = dlg.names}
        <div class="list">
          {#each folders as f (f.name)}
            {@const state = membership(f, names)}
            <button type="button" role="checkbox" aria-checked={state} onclick={() => run(() => setInFolder(f.name, names, state !== "true"))}>
              <span class="box" class:on={state !== "false"}>{#if state !== "false"}<Icon n={state === "true" ? "check" : "minus"} size={12} />{/if}</span>
              <span class="nm">{f.name}</span>
            </button>
          {/each}
        </div>
      {/if}
      <form onsubmit={submit} style="margin-top:12px">
        <div class="field"><Icon n="folder" size={15} /><input placeholder={dlg.type === "add" ? "New folder name" : "Folder name"} aria-label="Folder name" maxlength="40" use:focus bind:value={name} /></div>
        <div class="row" style="gap:8px;justify-content:flex-end;margin-top:14px">
          <button type="button" class="btn" onclick={onclose}>{dlg.type === "add" ? "Done" : "Cancel"}</button>
          <button type="submit" class="btn" disabled={!name.trim()}>{dlg.type === "add" ? "Create and add" : dlg.type === "new" ? "Create" : "Rename"}</button>
        </div>
      </form>
    {/if}
    {#if error}<div class="note warn" style="margin-top:12px"><span>{error}</span></div>{/if}
    {#if dlg.type === "delete"}
      {@const folder = dlg.folder}
      <div class="row" style="gap:8px;justify-content:flex-end;margin-top:12px">
        <button class="btn" onclick={onclose}>Cancel</button>
        <button class="btn danger" use:focus onclick={() => remove(folder)}><Icon n="trash" size={15} />Delete folder</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .scrim { position: fixed; inset: 0; z-index: 60; display: grid; place-items: center; background: rgba(5, 6, 12, 0.55); }
  .dlg { width: 360px; padding: 18px 20px; border-radius: 16px; }
  .list { display: flex; flex-direction: column; max-height: 220px; overflow-y: auto; margin-top: 10px; padding: 2px; }
  .list button { display: flex; flex: none; align-items: center; gap: 10px; height: 32px; padding: 0 8px; border: 0; border-radius: 8px; background: none; color: var(--t1); font-size: 13px; text-align: left; cursor: default; }
  .list button:hover, .list button:focus-visible { background: var(--s3); }
  .box { display: grid; flex: none; place-items: center; width: 16px; height: 16px; border-radius: 5px; border: 1.5px solid var(--line-hi); }
  .box.on { background: var(--accent-grad) border-box; background-origin: border-box; background-repeat: no-repeat; border-color: transparent; color: var(--accent-ink); }
  :global(html[data-theme=frost]) .box.on { background: linear-gradient(#fff,#D5DCEB) border-box; color: #0B0E16; }
  .nm { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
