// Dev-only mock of the editor_* / export_* commands for running the editor in a plain browser (npm run dev).
// Expects test media in ui/public/mock-editor/: clip.mp4 (video) and t1..t5.wav. Generate with ffmpeg, e.g.
//   ffmpeg -f lavfi -i testsrc2=s=1280x720:r=60:d=40 -c:v libx264 -pix_fmt yuv420p clip.mp4
//   ffmpeg -f lavfi -i "sine=f=220:d=40" -ac 2 t1.wav   (etc.)
import type { EditorInfo, ExportEstimate, ExportReq } from "./api";

const D = 40;
function peaks(seed: number) {
  return Array.from({ length: 800 }, (_, i) => Math.max(0.04, Math.abs(Math.sin(i * 0.09 * seed) * Math.sin(i * 0.013 + seed)) * (i % 97 < 8 ? 1 : 0.55)));
}
const TITLES = ["Master", "Game", "Discord", "Music", "Mic", "System"];
const info = (name: string): EditorInfo => ({
  name, path: `C:/Clips/${name}`, durationS: D, width: 1280, height: 720, fps: 60, videoCodec: "h264",
  videoUrlPath: "/mock-editor/clip.mp4",
  tracks: TITLES.map((title, index) => ({ index, title, filePath: `/mock-editor/t${Math.max(index, 1)}.wav`, peaks: peaks(index + 1) })),
  // A name containing "overlay" adds a KeyFraps layer: overlay.mp4 (colour over alpha, starts at 2 s).
  overlay: name.includes("overlay") ? { filePath: "/mock-editor/overlay.mp4", x: 840, y: 40, w: 400, h: 200, startS: 2 } : null,
  markers: [{ kind: "kill", t: 4 }, { kind: "headshot", t: 9.5 }, { kind: "kill", t: 14 }, { kind: "multikill", t: 21 }, { kind: "death", t: 31 }],
});
const LIMIT: Record<string, number> = { discord: 20, discordNitro: 50 };
const est = (r: ExportReq): ExportEstimate => {
  const len = (r.outS - r.inS) / (r.preset === "original" ? 1 : r.speed);
  const mb = r.preset === "youtube" ? len * 1.1 : r.preset === "original" ? len * 2.4 : Math.min(LIMIT[r.preset], len * 0.6);
  return { sizeBytes: Math.round(mb * 1048576), width: r.preset === "discord" ? 1280 : 1920, height: r.preset === "discord" ? 720 : 1080, fps: r.preset === "discord" ? 30 : 60, videoKbps: Math.round((mb * 8192) / len), codec: r.preset === "youtube" ? "H.264" : "HEVC" };
};
const emit = (detail: unknown) => window.dispatchEvent(new CustomEvent("mock-export", { detail }));
let timer: ReturnType<typeof setInterval> | undefined;

export async function mockCall<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  let r: unknown;
  switch (cmd) {
    case "editor_open": r = info(args.name as string); break;
    case "export_estimate": r = est(args.req as ExportReq); break;
    case "export_start": {
      const req = args.req as ExportReq, id = "job1";
      let p = 0;
      timer = setInterval(() => {
        p += 0.08;
        if (p >= 1) { clearInterval(timer); emit({ type: "done", jobId: id, path: "C:/Clips/export/out.mp4", sizeBytes: est(req).sizeBytes }); }
        else emit({ type: "progress", jobId: id, progress: p, etaS: Math.round((1 - p) * 12) });
      }, 400);
      r = id; break;
    }
    case "export_cancel": clearInterval(timer); break;
    default: break;
  }
  return r as T;
}
