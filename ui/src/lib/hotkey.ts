// Formats a keydown as "Ctrl+Alt+Shift+Z" using names the recorder's hotkey parser accepts.
const NAMED: Record<string, string> = {
  Space: "Space", Enter: "Enter", Tab: "Tab", Insert: "Insert", Delete: "Delete", Home: "Home", End: "End",
  PageUp: "PgUp", PageDown: "PgDn", ArrowUp: "Up", ArrowDown: "Down", ArrowLeft: "Left", ArrowRight: "Right",
  PrintScreen: "PrintScreen", Pause: "Pause", ScrollLock: "ScrollLock", Minus: "Minus", Equal: "Equal",
  Comma: "Comma", Period: "Period", Slash: "Slash", Semicolon: "Semicolon", Quote: "Quote",
  Backquote: "Backquote", BracketLeft: "[", BracketRight: "]", Backslash: "Backslash",
};
export function keyName(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit\d$/.test(code)) return code.slice(5);
  if (/^F\d{1,2}$/.test(code)) return code;
  if (/^Numpad\d$/.test(code)) return code;
  return NAMED[code] ?? null;
}
export function modifiers(e: KeyboardEvent): string[] {
  const m: string[] = [];
  if (e.ctrlKey) m.push("Ctrl");
  if (e.altKey) m.push("Alt");
  if (e.shiftKey) m.push("Shift");
  if (e.metaKey) m.push("Win");
  return m;
}
export const isModifierCode = (c: string) => /^(Control|Alt|Shift|Meta|OS)(Left|Right)?$/.test(c);
