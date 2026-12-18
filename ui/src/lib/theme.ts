import v2 from "../../../design/ui-kit/theme-v2.css?raw";
import type { Theme } from "./api";

/** Injects design/ui-kit/theme-v2.css nested under html[data-theme=frost] (single source, no copy). */
export function installFrost() {
  const kf: string[] = [];
  let body = v2
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/@keyframes[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, (m) => (kf.push(m), ""))
    .replace(/--glass-blur(-strong)?:[^;]*;/g, "") // keep the liquid-glass filter from app.css
    .replace(/:root\s*\{/g, "& {");
  const el = document.createElement("style");
  el.textContent = `html[data-theme=frost]{${body}}\n${kf.join("\n")}`;
  document.head.appendChild(el);
}

const EMBER = ["#FFC24D", "#FF7A3D", "#FF3D6E", "#160A08"];
export function applyTheme(t: Theme) {
  const root = document.documentElement;
  root.dataset.theme = t;
  const s = root.style;
  if (t === "ember") {
    ["a", "b", "c", "ink"].forEach((k, i) => s.setProperty(`--accent-${k}`, EMBER[i]));
  } else {
    ["a", "b", "c", "ink"].forEach((k) => s.removeProperty(`--accent-${k}`));
  }
}
