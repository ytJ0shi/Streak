// "What's new": shown once on the first start of a new version, and on demand from the Updates card.
import changelog from "../../../CHANGELOG.md?raw";
import { between, compareVersions, sections, type Section } from "./changelog";

const KEY = "seenVersion";
const bundled = sections(changelog);

/** Read while the app loads, before any page can write to localStorage. */
function unseen(): Section[] {
  try {
    const seen = localStorage.getItem(KEY);
    // No key: an existing install from 1.6.0 or older has other entries, a fresh one has none.
    const list =
      seen === null
        ? localStorage.length ? bundled.filter((s) => s.version === __APP_VERSION__) : []
        : compareVersions(__APP_VERSION__, seen) > 0 ? between(bundled, seen, __APP_VERSION__) : [];
    if (!list.length && (seen === null || compareVersions(__APP_VERSION__, seen) > 0)) markSeen();
    return list;
  } catch {
    return [];
  }
}

function markSeen() {
  try { localStorage.setItem(KEY, __APP_VERSION__); } catch { /* quota */ }
}

export const whatsNew = $state({
  unseen: unseen(),
  /** Set once it is known whether the app was started to open a clip. */
  ready: false,
  /** Opened from the Updates card. */
  reopened: false,
});

export const history = between(bundled, null, __APP_VERSION__);

export function closeWhatsNew() {
  if (whatsNew.unseen.length) markSeen();
  whatsNew.unseen = [];
  whatsNew.reopened = false;
}
