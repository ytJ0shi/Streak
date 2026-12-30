// The In/Out points the editor saved for a clip (localStorage `editor:<name>`), as the library reads them.
export type Trim = { inS: number; outS: number };
const key = (name: string) => `editor:${name}`;
const SLACK = 0.05; // closer than this to both ends is the whole clip

/** The trimmed range, or null if the clip was not trimmed (or the saved state is unusable). */
export function trimOf(name: string, duration: number): Trim | null {
  try {
    const s = JSON.parse(localStorage.getItem(key(name)) ?? "null");
    if (!s || !(duration > 0)) return null;
    const at = (v: unknown, or: number) => (typeof v === "number" && Number.isFinite(v) ? Math.max(0, Math.min(v, duration)) : or);
    const inS = at(s.inS, 0), outS = at(s.outS, duration);
    if (outS - inS < SLACK) return null;
    return inS > SLACK || duration - outS > SLACK ? { inS, outS } : null;
  } catch { return null; }
}
export const removeTrim = (name: string) => localStorage.removeItem(key(name));

// "Hover preview" setting (General).
export const hoverWholeClip = () => localStorage.getItem("hoverPreview") === "whole";
export const setHoverWholeClip = (whole: boolean) => localStorage.setItem("hoverPreview", whole ? "whole" : "trim");
