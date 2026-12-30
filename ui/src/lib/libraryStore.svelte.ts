// Library state that outlives the page, so that coming back from the editor finds it as it was.
import type { Clip, Folder, StorageUsage } from "./api";
import { removeTrim } from "./trim";

export const lib = $state({
  clips: [] as Clip[], folders: [] as Folder[], usage: null as StorageUsage | null, loaded: false,
  game: "All", favOnly: false, evOnly: false, rawOnly: false, q: "",
  view: "", // "" = all clips, "f:<folder name>" or "w:<weapon id>"
  limit: 60, scrollTop: 0,
  filterKey: "", // the filters `limit` and `scrollTop` belong to
  order: [] as string[], // what the library showed when a clip was opened; [] = all clips
  exporting: null as { folder: string; clips: Clip[] } | null, // the folder export dialog is open
  last: "", // clip last open in the editor, to be brought into view once
});

/** Drops a deleted clip. */
export function forget(name: string) {
  lib.clips = lib.clips.filter((c) => c.name !== name);
  lib.order = lib.order.filter((n) => n !== name);
  removeTrim(name);
}
