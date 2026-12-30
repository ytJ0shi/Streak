import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type EventAction = "Off" | "Marker" | "AutoSave";
export type Config = {
  buffer_seconds: number; fps: number; resolution: "Native" | "P900" | "P720";
  codec: "Hevc" | "H264" | "Av1"; encoder?: "auto" | "amf" | "nvenc" | "mf"; quality: "Tiny" | "Low" | "Medium" | "High" | "Max" | "Custom";
  custom_bitrate_kbps: number; monitor: number; capture_cursor: boolean; hotkey_save: string;
  clips_dir: string | null; ram_limit_mb: number; min_free_ram_mb: number;
  audio: { game_apps: string[]; discord_apps: string[]; music_apps: string[]; mic_enabled: boolean; mic_device: string | null; mic_is_output?: boolean; system_exclude?: string[]; bitrate_kbps: number; mic_channel?: "auto" | "left" | "right" | "mix"; mic_gain_db?: number };
  general: { autostart: boolean; save_sound: boolean; toast: boolean; auto_clip_sound?: boolean; auto_clip_toast?: boolean };
  storage: { buffer_dir: string | null; cleanup_enabled: boolean; cleanup_max_gb: number };
  games: {
    cs2: { enabled: boolean; kill: EventAction; headshot: EventAction; multikill: EventAction; ace: EventAction; death: EventAction; victory: EventAction; pre_seconds: number; post_seconds: number; merge_seconds: number };
    fortnite: { enabled: boolean; kill: EventAction; headshot: EventAction; multikill: EventAction; ace: EventAction; death: EventAction; victory: EventAction; pre_seconds: number; post_seconds: number; merge_seconds: number };
    fortnite_hud_scale: number;
    gsi: { port: number; token: string | null };
  };
};
export type Status = {
  paused: boolean; game: string | null; buffer_filled_s: number; buffer_max_s: number; backend: string;
  buffer_ram_mb: number; buffer_disk_mb: number; width: number; height: number; fps: number;
  cpu_percent: number; working_set_mb: number; audio_ok: boolean; cs2_events: boolean; fortnite_state?: "" | "off" | "waiting" | "in_match" | "won" | "dead"; last_clip: string | null; state?: string; encoder?: string;
};
export type Monitor = { index: number; name: string; width: number; height: number; refresh_hz: number; primary: boolean };
export type Estimate = { video_kbps: number; total_kbps: number; mb_per_min: number; buffer_ram_mb: number; clip30_mb: number; out_w: number; out_h: number };
export type Effect = "none" | "mica" | "acrylic";
export type Theme = "frost" | "photon" | "ember";
export type UiSettings = { window_effect: Effect; theme: Theme; auto_update_check?: boolean | null };

type Req = { type: "status" } | { type: "reload_config" } | { type: "save_clip" } | { type: "set_paused"; paused: boolean };
type Resp = ({ type: "status" } & Status) | { type: "ok" } | { type: "error"; message: string };

export const ipc = (request: Req) => invoke<Resp>("ipc_request", { request });
export const getConfig = () => invoke<Config>("get_config");
export const saveConfig = (config: Config) => invoke<{ config: Config; reloaded: boolean }>("save_config", { config });
export const estimate = (config: Config, nativeW: number, nativeH: number) =>
  invoke<Estimate>("estimate", { config, nativeW, nativeH });
export const listMonitors = () => invoke<Monitor[]>("list_monitors");
export const monitorThumbnail = (index: number) => invoke<string>("monitor_thumbnail", { index });
export const listRunningApps = () => invoke<string[]>("list_running_apps");
export type AudioDevices = { inputs: { name: string }[]; outputs: { name: string }[]; defaultInput: string | null };
export const listAudioDevices = () => invoke<AudioDevices>("list_audio_devices");
export const startRecorder = () => invoke<void>("start_recorder");
export const getUiSettings = () => invoke<UiSettings>("get_ui_settings");
export const setUiSettings = (settings: UiSettings) => invoke<UiSettings>("set_ui_settings", { settings });

export type Marker = { kind: string; count: number; t: number; weapon?: string };
export type Clip = {
  name: string; path: string; size: number; mtime_ms: number; game: string; auto: boolean;
  duration_s: number; width: number; height: number; fps: number; markers: Marker[]; favorite: boolean;
};
export type StorageUsage = { used_bytes: number; free_bytes: number; clip_count: number; cleanup_enabled: boolean; cleanup_max_gb: number };
export const listClips = () => invoke<Clip[]>("list_clips");
export const thumbnail = (name: string) => invoke<string>("thumbnail", { name });
export const setFavorite = (name: string, favorite: boolean) => invoke<void>("set_favorite", { name, favorite });
export const deleteClip = (name: string) => invoke<void>("delete_clip", { name });
export const revealClip = (name: string) => invoke<void>("reveal_clip", { name });
export const openLicenses = () => invoke<void>("open_licenses");
/** `notes` come from the unsigned manifest: show them as plain text only. */
export type UpdateInfo = { version: string; notes: string | null };
export const updateCheck = () => invoke<UpdateInfo | null>("update_check");
export const updateInstall = () => invoke<void>("update_install");
export const onUpdateProgress = (cb: (percent: number | null) => void) => listen<number | null>("update-progress", (e) => cb(e.payload));
export const openClipsFolder = () => invoke<void>("open_clips_folder");
export const storageUsage = () => invoke<StorageUsage>("storage_usage");

// Virtual clip folders; every mutation returns the updated list.
export type Folder = { name: string; clips: string[] };
export const listFolders = () => invoke<Folder[]>("list_folders");
export const createFolder = (name: string) => invoke<Folder[]>("create_folder", { name });
export const renameFolder = (name: string, newName: string) => invoke<Folder[]>("rename_folder", { name, newName });
export const deleteFolder = (name: string) => invoke<Folder[]>("delete_folder", { name });
export const setInFolder = (folder: string, names: string[], add: boolean) => invoke<Folder[]>("set_in_folder", { folder, names, add });

// ---- Editor (M6) ----
export type EditorTrack = { index: number; title: string; filePath: string; peaks: number[] };
export type EditorInfo = {
  name: string; path: string; durationS: number; width: number; height: number; fps: number; videoCodec: string;
  videoUrlPath: string; tracks: EditorTrack[]; markers: { kind: string; t: number }[];
  overlay?: (Rect & { filePath: string; startS: number }) | null;
};
export type Rect = { x: number; y: number; w: number; h: number };
export type Preset = "discord" | "discordNitro" | "youtube" | "original";
export type ExportReq = { name: string; inS: number; outS: number; preset: Preset; tracks: { index: number; gain: number; muted: boolean }[];
  overlay: boolean; overlayRect?: Rect;
  speed: number; keepPitch: boolean;
};
export type ExportEstimate = { sizeBytes: number; width: number; height: number; fps: number; videoKbps: number; codec: string };
export type ExportEvent =
  | { type: "progress"; jobId: string; progress: number; etaS: number }
  | { type: "done"; jobId: string; path: string; sizeBytes: number }
  | { type: "error"; jobId: string; message: string };

// Outside Tauri (plain Vite dev server) the editor commands are served by lib/editorMock.ts.
const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!inTauri && import.meta.env.DEV) return (await import("./editorMock")).mockCall<T>(cmd, args);
  return invoke<T>(cmd, args);
}
export const fileUrl = (p: string) => (inTauri ? convertFileSrc(p) : p);
export const editorOpen = (name: string) => call<EditorInfo>("editor_open", { name });
export const exportEstimate = (req: ExportReq) => call<ExportEstimate>("export_estimate", { req });
export const exportStart = (req: ExportReq) => call<string>("export_start", { req });
export const exportCancel = (jobId: string) => call<void>("export_cancel", { jobId });
export const copyFileToClipboard = (path: string) => call<void>("copy_file_to_clipboard", { path });
export const revealPath = (path: string) => call<void>("reveal_path", { path });

/** Subscribe to export-progress / export-done / export-error; returns an unsubscribe function. */
export function onExportEvent(cb: (e: ExportEvent) => void): () => void {
  if (!inTauri && import.meta.env.DEV) {
    const h = (e: Event) => cb((e as CustomEvent<ExportEvent>).detail);
    window.addEventListener("mock-export", h);
    return () => window.removeEventListener("mock-export", h);
  }
  const subs = [
    listen<{ jobId: string; progress: number; etaS: number }>("export-progress", (e) => cb({ type: "progress", ...e.payload })),
    listen<{ jobId: string; path: string; sizeBytes: number }>("export-done", (e) => cb({ type: "done", ...e.payload })),
    listen<{ jobId: string; message: string }>("export-error", (e) => cb({ type: "error", ...e.payload })),
  ];
  return () => subs.forEach((s) => s.then((f) => f()));
}
export const takePendingOpen = () => invoke<string | null>("take_pending_open");
export const onOpenClip = (cb: (name: string) => void) => listen<string>("open-clip", (e) => cb(e.payload));

export type Cs2CfgStatus = { cs2Found: boolean; cfgPath: string | null; installed: boolean; cs2Running: boolean };
export const cs2CfgStatus = () => invoke<Cs2CfgStatus>("cs2_cfg_status");
export const cs2InstallCfg = () => invoke<Cs2CfgStatus>("cs2_install_cfg");

// ---- Folder export ----
export type FolderClipReq = { name: string; inS?: number; outS?: number; overlay?: boolean; overlaySize?: number };
export type FolderExportReq = { folder: string; clips: FolderClipReq[]; preset: Preset; markers: boolean };
export type FolderExportEvent =
  /** `index` is 1-based, `progress` 0..1 over the whole folder. */
  | { jobId: string; type: "progress"; index: number; total: number; name: string; progress: number; etaS: number }
  | { jobId: string; type: "done"; path: string; exported: number; failed: { name: string; message: string }[]; cancelled: boolean };
/** Resolves to the job id; cancel with `exportCancel`. */
export const folderExportStart = (req: FolderExportReq) => call<string>("folder_export_start", req);
/** Subscribe to folder-export; returns an unsubscribe function. */
export function onFolderExport(cb: (e: FolderExportEvent) => void): () => void {
  if (!inTauri && import.meta.env.DEV) return () => {};
  const sub = listen<FolderExportEvent>("folder-export", (e) => cb(e.payload));
  return () => void sub.then((f) => f());
}
