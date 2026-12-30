// The markdown subset of CHANGELOG.md and of the update notes. The notes come from the unsigned update
// manifest, so everything stays plain text: unknown or broken syntax is shown as it is written.

export type Span = { kind: "text" | "bold" | "code"; text: string };
export type Block =
  | { kind: "heading"; spans: Span[] }
  | { kind: "list"; items: Span[][] }
  | { kind: "paragraph"; spans: Span[] };
export type Section = { version: string; text: string };

const VERSION_HEADING = /^## +(\d+\.\d+\.\d+)[ \t]*$/;

/** The `## x.y.z` sections, in file order. Text before the first one is dropped. */
export function sections(md: string): Section[] {
  const found: { version: string; lines: string[] }[] = [];
  for (const line of md.split(/\r?\n/)) {
    const version = VERSION_HEADING.exec(line)?.[1];
    if (version) found.push({ version, lines: [line] });
    else found[found.length - 1]?.lines.push(line);
  }
  return found.map((s) => ({ version: s.version, text: s.lines.join("\n").trim() }));
}

/** Numeric, so 1.10.0 is newer than 1.9.0. */
export function compareVersions(a: string, b: string): number {
  const x = a.split("."), y = b.split(".");
  for (let i = 0; i < 3; i++) {
    const d = (parseInt(x[i], 10) || 0) - (parseInt(y[i], 10) || 0);
    if (d) return Math.sign(d);
  }
  return 0;
}

/** Sections newer than `after` (all if null) and not newer than `upTo` (no limit if null). */
export function between(all: Section[], after: string | null, upTo: string | null): Section[] {
  return all
    .filter((s) => (after === null || compareVersions(s.version, after) > 0) && (upTo === null || compareVersions(s.version, upTo) <= 0))
    .sort((a, b) => compareVersions(b.version, a.version));
}

function spans(text: string): Span[] {
  const out: Span[] = [];
  let plain = "";
  // **bold**, `code`, [label](url); a link is reduced to its label.
  const token = /\*\*([^*]+)\*\*|`([^`]+)`|\[([^[\]]+)\]\([^()\s]*\)/g;
  let end = 0;
  for (const m of text.matchAll(token)) {
    plain += text.slice(end, m.index);
    end = m.index + m[0].length;
    if (m[3] !== undefined) { plain += m[3]; continue; }
    if (plain) out.push({ kind: "text", text: plain });
    plain = "";
    out.push(m[1] !== undefined ? { kind: "bold", text: m[1] } : { kind: "code", text: m[2] });
  }
  plain += text.slice(end);
  if (plain) out.push({ kind: "text", text: plain });
  return out;
}

export function parse(md: string): Block[] {
  const blocks: Block[] = [];
  let open = false; // a list or paragraph that the next line may continue
  for (const raw of md.split(/\r?\n/)) {
    const line = raw.trim();
    const heading = /^#{1,6} +(.*)$/.exec(line);
    const bullet = /^[-*] +(.*)$/.exec(line);
    const last = open ? blocks[blocks.length - 1] : undefined;
    if (!line) {
      open = false;
    } else if (heading) {
      blocks.push({ kind: "heading", spans: spans(heading[1]) });
      open = false;
    } else if (bullet) {
      if (last?.kind === "list") last.items.push(spans(bullet[1]));
      else blocks.push({ kind: "list", items: [spans(bullet[1])] });
      open = true;
    } else if (last?.kind === "paragraph") {
      last.spans.push(...spans(` ${line}`));
    } else {
      blocks.push({ kind: "paragraph", spans: spans(line) });
      open = true;
    }
  }
  return blocks;
}
