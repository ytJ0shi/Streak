import type { Clip } from "./api";

// CS2 weapon ids as written into clip sidecars (kill/headshot markers).
const NAMES: Record<string, string> = {
  ak47: "AK-47", aug: "AUG", awp: "AWP", famas: "FAMAS", g3sg1: "G3SG1", galilar: "Galil AR", m4a1: "M4A4",
  m4a1_silencer: "M4A1-S", scar20: "SCAR-20", sg556: "SG 553", ssg08: "SSG 08",
  cz75a: "CZ75-Auto", deagle: "Desert Eagle", elite: "Dual Berettas", fiveseven: "Five-SeveN", glock: "Glock-18",
  hkp2000: "P2000", p250: "P250", revolver: "R8 Revolver", tec9: "Tec-9", usp_silencer: "USP-S",
  bizon: "PP-Bizon", mac10: "MAC-10", mp5sd: "MP5-SD", mp7: "MP7", mp9: "MP9", p90: "P90", ump45: "UMP-45",
  mag7: "MAG-7", nova: "Nova", sawedoff: "Sawed-Off", xm1014: "XM1014", m249: "M249", negev: "Negev",
  taser: "Zeus x27", knife: "Knife",
  decoy: "Decoy Grenade", flashbang: "Flashbang", hegrenade: "HE Grenade", incgrenade: "Incendiary Grenade",
  molotov: "Molotov", smokegrenade: "Smoke Grenade",
};

export const weaponName = (id: string) => NAMES[id] ?? id.replaceAll("_", " ").toUpperCase();

export type Weapon = { id: string; label: string; count: number };

/** Automatic weapon folders: every weapon with kills in the clips, most clips first. */
export function weaponFolders(clips: Clip[]): Weapon[] {
  const counts = new Map<string, number>();
  for (const c of clips)
    for (const id of new Set(c.markers.flatMap((m) => (m.weapon ? [m.weapon] : []))))
      counts.set(id, (counts.get(id) ?? 0) + 1);
  return Array.from(counts, ([id, count]) => ({ id, label: weaponName(id), count }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
}
