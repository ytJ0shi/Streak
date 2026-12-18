import { getConfig, saveConfig, listMonitors, estimate, ipc, type Config, type Status, type Monitor, type Estimate } from "./api";

export const st = $state({
  cfg: null as Config | null,
  saved: "",
  loadError: "",
  saveError: "",
  saving: false,
  notRunningNote: false,
  monitors: [] as Monitor[],
  est: null as Estimate | null,
  status: null as Status | null,
  online: false,
});

export const isDirty = () => st.cfg !== null && JSON.stringify(st.cfg) !== st.saved;

export async function loadConfig() {
  try {
    st.cfg = await getConfig();
    st.saved = JSON.stringify(st.cfg);
    st.loadError = "";
  } catch (e) {
    st.loadError = String(e);
  }
  try { st.monitors = await listMonitors(); } catch { /* ignore */ }
}

export function discard() {
  if (st.saved) st.cfg = JSON.parse(st.saved);
}

export async function save() {
  if (!st.cfg) return;
  st.saving = true;
  st.saveError = "";
  try {
    const r = await saveConfig($state.snapshot(st.cfg) as Config);
    st.cfg = r.config;
    st.saved = JSON.stringify(r.config);
    st.notRunningNote = !r.reloaded;
  } catch (e) {
    st.saveError = String(e);
  } finally {
    st.saving = false;
  }
}

export async function refreshStatus() {
  try {
    const r = await ipc({ type: "status" });
    if (r.type === "status") { st.status = r; st.online = true; return; }
  } catch { /* offline */ }
  st.online = false;
  st.status = null;
}

export async function refreshEstimate() {
  if (!st.cfg) return;
  const m = st.monitors.find((x) => x.index === st.cfg!.monitor) ?? st.monitors.find((x) => x.primary) ?? st.monitors[0];
  try { st.est = await estimate($state.snapshot(st.cfg) as Config, m?.width ?? 1920, m?.height ?? 1080); } catch { /* ignore */ }
}
