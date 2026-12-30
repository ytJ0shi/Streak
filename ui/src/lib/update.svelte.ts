import { updateCheck, updateInstall, onUpdateProgress } from "./api";

export const upd = $state({
  auto: true,
  /** Newer version, if the last check found one. */
  version: null as string | null,
  /** Its release notes, if the manifest has any. */
  notes: null as string | null,
  busy: "" as "" | "checking" | "installing",
  checked: false,
  percent: null as number | null,
  error: "",
});

/** `quiet` (check on startup): failures only go to the log. */
export async function checkForUpdate(quiet = false) {
  if (upd.busy) return;
  upd.busy = "checking";
  upd.error = "";
  try {
    const found = await updateCheck();
    upd.version = found?.version ?? null;
    upd.notes = found?.notes ?? null;
    upd.checked = true;
  } catch (e) {
    if (!quiet) upd.error = String(e);
  } finally {
    upd.busy = "";
  }
}

export async function installUpdate() {
  if (upd.busy) return;
  upd.busy = "installing";
  upd.error = "";
  upd.percent = null;
  let unlisten: (() => void) | undefined;
  try {
    unlisten = await onUpdateProgress((p) => (upd.percent = p));
    await updateInstall(); // the app exits on success
  } catch (e) {
    upd.error = String(e);
    upd.busy = "";
  } finally {
    unlisten?.();
  }
}
