//! Parser for hotkey strings like `Alt+F9` or `Ctrl+Alt+Shift+Z` (case-insensitive).

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use std::str::FromStr;

/// Parses a hotkey combo: zero or more modifiers followed by exactly one key, joined by `+`.
pub fn parse_hotkey(s: &str) -> Result<HotKey, String> {
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;
    let parts: Vec<&str> = s.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("empty part in hotkey {s:?}"));
    }
    for part in parts {
        let lower = part.to_ascii_lowercase();
        let m = match lower.as_str() {
            "ctrl" | "control" | "strg" => Some(Modifiers::CONTROL),
            "alt" => Some(Modifiers::ALT),
            "shift" => Some(Modifiers::SHIFT),
            "win" | "windows" | "super" | "meta" | "cmd" => Some(Modifiers::SUPER),
            _ => None,
        };
        if let Some(m) = m {
            mods |= m;
        } else {
            if key.is_some() {
                return Err(format!("more than one key in hotkey {s:?}"));
            }
            key = Some(parse_key(&lower).ok_or_else(|| format!("unknown key {part:?}"))?);
        }
    }
    let key = key.ok_or_else(|| format!("no key in hotkey {s:?}"))?;
    Ok(HotKey::new((!mods.is_empty()).then_some(mods), key))
}

fn parse_key(lower: &str) -> Option<Code> {
    let b = lower.as_bytes();
    let name: String = match lower {
        _ if b.len() == 1 && b[0].is_ascii_lowercase() => format!("Key{}", lower.to_uppercase()),
        _ if b.len() == 1 && b[0].is_ascii_digit() => format!("Digit{lower}"),
        _ if b.len() >= 2
            && b[0] == b'f'
            && lower[1..]
                .parse::<u8>()
                .is_ok_and(|n| (1..=24).contains(&n)) =>
        {
            format!("F{}", &lower[1..])
        }
        _ if lower.starts_with("numpad") && lower.len() == 7 && b[6].is_ascii_digit() => {
            format!("Numpad{}", &lower[6..])
        }
        "esc" | "escape" => "Escape".into(),
        "space" => "Space".into(),
        "enter" | "return" => "Enter".into(),
        "tab" => "Tab".into(),
        "backspace" => "Backspace".into(),
        "del" | "delete" => "Delete".into(),
        "ins" | "insert" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pgup" | "pageup" => "PageUp".into(),
        "pgdn" | "pagedown" => "PageDown".into(),
        "up" => "ArrowUp".into(),
        "down" => "ArrowDown".into(),
        "left" => "ArrowLeft".into(),
        "right" => "ArrowRight".into(),
        "printscreen" | "prtsc" => "PrintScreen".into(),
        "pause" => "Pause".into(),
        "scrolllock" => "ScrollLock".into(),
        "-" | "minus" => "Minus".into(),
        "=" | "equal" => "Equal".into(),
        "," | "comma" => "Comma".into(),
        "." | "period" => "Period".into(),
        "/" | "slash" => "Slash".into(),
        ";" | "semicolon" => "Semicolon".into(),
        "'" | "quote" => "Quote".into(),
        "`" | "backquote" => "Backquote".into(),
        "[" => "BracketLeft".into(),
        "]" => "BracketRight".into(),
        "\\" | "backslash" => "Backslash".into(),
        _ => return None,
    };
    Code::from_str(&name).ok()
}

/// Display form of a hotkey string: `alt+f9` -> `Alt+F9`, `strg + shift + z` -> `Ctrl+Shift+Z`.
pub fn hotkey_label(s: &str) -> String {
    s.split('+')
        .map(|p| {
            let p = p.trim();
            let lower = p.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" | "strg" => "Ctrl".to_string(),
                "alt" => "Alt".to_string(),
                "shift" => "Shift".to_string(),
                "win" | "windows" | "super" | "meta" | "cmd" => "Win".to_string(),
                _ if lower.len() <= 3 => lower.to_uppercase(),
                _ => {
                    let mut c = lower.chars();
                    c.next()
                        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                        .unwrap_or_default()
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_and_complex() {
        let h = parse_hotkey("Alt+F9").unwrap();
        assert_eq!(h, HotKey::new(Some(Modifiers::ALT), Code::F9));
        let h = parse_hotkey(" ctrl + ALT+shift + z ").unwrap();
        assert_eq!(
            h,
            HotKey::new(
                Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
                Code::KeyZ
            )
        );
        assert_eq!(
            parse_hotkey("Strg+Alt+Shift+F12").unwrap(),
            HotKey::new(
                Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
                Code::F12
            )
        );
    }

    #[test]
    fn keys() {
        assert_eq!(parse_hotkey("F9").unwrap(), HotKey::new(None, Code::F9));
        assert_eq!(
            parse_hotkey("win+5").unwrap(),
            HotKey::new(Some(Modifiers::SUPER), Code::Digit5)
        );
        assert_eq!(
            parse_hotkey("Ctrl+Numpad3").unwrap(),
            HotKey::new(Some(Modifiers::CONTROL), Code::Numpad3)
        );
        assert_eq!(
            parse_hotkey("Alt+PgUp").unwrap(),
            HotKey::new(Some(Modifiers::ALT), Code::PageUp)
        );
    }

    #[test]
    fn errors() {
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("Ctrl+").is_err());
        assert!(parse_hotkey("Ctrl+Alt").is_err());
        assert!(parse_hotkey("A+B").is_err());
        assert!(parse_hotkey("Ctrl+F25").is_err());
        assert!(parse_hotkey("Ctrl+Banana").is_err());
    }

    #[test]
    fn labels() {
        assert_eq!(hotkey_label("alt+f9"), "Alt+F9");
        assert_eq!(hotkey_label(" strg + SHIFT+z "), "Ctrl+Shift+Z");
        assert_eq!(hotkey_label("ctrl+space"), "Ctrl+Space");
    }
}
