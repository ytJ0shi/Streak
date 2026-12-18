import { invoke } from "@tauri-apps/api/core";

export type EventAction = "Off" | "Marker" | "AutoSave";
export type Config = {
  buffer_seconds: number; fps: number; resolution: "Native" | "P900" | "P720";
  codec: "Hevc" | "H264" | "Av1"; quality: "Tiny" | "Low" | "Medium" | "High" | "Max" | "Custom";
  custom_bitrate_kbps: number; monitor: number; capture_cursor: boolean; hotkey_save: string;
  clips_dir: string | null; ram_limit_mb: number; min_free_ram_mb: number;
  audio: { game_apps: string[]; discord_apps: string[]; music_apps: string[]; mic_enabled: boolean; mic_device: string | null; bitrate_kbps: number };
  general: { autostart: boolean; save_sound: boolean; toast: boolean };
  storage: { buffer_dir: string | null; cleanup_enabled: boolean; cleanup_max_gb: number };
  games: {
    cs2: { enabled: boolean; kill: EventAction; headshot: EventAction; multikill: EventAction; ace: EventAction; death: EventAction; pre_seconds: number; post_seconds: number; merge_seconds: number };
    gsi: { port: number; token: string | null };
  };
};
export type Status = {
  paused: boolean; game: string | null; buffer_filled_s: number; buffer_max_s: number; backend: string;
  buffer_ram_mb: number; buffer_disk_mb: number; width: number; height: number; fps: number;
  cpu_percent: number; working_set_mb: number; audio_ok: boolean; cs2_events: boolean; last_clip: string | null;
};
export type Monitor = { index: number; name: string; width: number; height: number; refresh_hz: number; primary: boolean };
export type Estimate = { video_kbps: number; total_kbps: number; mb_per_min: number; buffer_ram_mb: number; clip30_mb: number; out_w: number; out_h: number };
export type Effect = "none" | "mica" | "acrylic";
export type Theme = "frost" | "photon" | "ember";
export type UiSettings = { window_effect: Effect; theme: Theme };

type Req = { type: "status" } | { type: "reload_config" } | { type: "save_clip" } | { type: "set_paused"; paused: boolean };
type Resp = ({ type: "status" } & Status) | { type: "ok" } | { type: "error"; message: string };

export const ipc = (request: Req) => invoke<Resp>("ipc_request", { request });
export const getConfig = () => invoke<Config>("get_config");
export const saveConfig = (config: Config) => invoke<{ config: Config; reloaded: boolean }>("save_config", { config });
export const estimate = (config: Config, nativeW: number, nativeH: number) =>
  invoke<Estimate>("estimate", { config, nativeW, nativeH });
export const listMonitors = () => invoke<Monitor[]>("list_monitors");
export const listRunningApps = () => invoke<string[]>("list_running_apps");
export const startRecorder = () => invoke<void>("start_recorder");
export const getUiSettings = () => invoke<UiSettings>("get_ui_settings");
export const setUiSettings = (settings: UiSettings) => invoke<UiSettings>("set_ui_settings", { settings });

export type Marker = { kind: string; count: number; t: number };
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
export const openClipsFolder = () => invoke<void>("open_clips_folder");
export const storageUsage = () => invoke<StorageUsage>("storage_usage");
