//! X keysyms for key names and characters.

use anyhow::{Result, bail};

fn named(name: &str) -> Option<i32> {
    Some(match name {
        "ctrl" | "control" => 0xFFE3,
        "shift" => 0xFFE1,
        "alt" => 0xFFE9,
        "super" | "meta" | "win" => 0xFFEB,
        "altgr" => 0xFE03,
        "enter" | "return" => 0xFF0D,
        "tab" => 0xFF09,
        "escape" | "esc" => 0xFF1B,
        "backspace" => 0xFF08,
        "delete" | "del" => 0xFFFF,
        "insert" => 0xFF63,
        "home" => 0xFF50,
        "end" => 0xFF57,
        "pageup" => 0xFF55,
        "pagedown" => 0xFF56,
        "left" => 0xFF51,
        "up" => 0xFF52,
        "right" => 0xFF53,
        "down" => 0xFF54,
        "space" => 0x20,
        "menu" => 0xFF67,
        "capslock" => 0xFFE5,
        "plus" => 0x2B,
        f if f.len() > 1 && f.starts_with('f') => {
            let n: i32 = f[1..].parse().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            0xFFBD + n
        }
        _ => return None,
    })
}

pub fn char_keysym(c: char) -> i32 {
    match c {
        '\n' => 0xFF0D,
        '\t' => 0xFF09,
        c if (' '..='~').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) => c as i32,
        c => 0x0100_0000 | c as i32,
    }
}

/// "ctrl+shift+t" -> keysyms in press order.
pub fn parse_combo(combo: &str) -> Result<Vec<i32>> {
    let parts: Vec<&str> = combo.split('+').map(str::trim).collect();
    let mut syms = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let lower = part.to_lowercase();
        let sym = if let Some(s) = named(&lower) {
            s
        } else {
            let mut chars = part.chars();
            match (chars.next(), chars.next()) {
                // A lone letter after modifiers means the key, not the capital.
                (Some(c), None) if i > 0 => char_keysym(c.to_ascii_lowercase()),
                (Some(c), None) => char_keysym(c),
                _ => bail!("unknown key: {part}"),
            }
        };
        syms.push(sym);
    }
    if syms.is_empty() {
        bail!("no keys given");
    }
    Ok(syms)
}

/// "ctrl+shift+t" -> "Ctrl + Shift + T", for the on-screen key display.
pub fn combo_label(combo: &str) -> String {
    combo
        .split('+')
        .map(|p| {
            let p = p.trim();
            match p.to_lowercase().as_str() {
                "ctrl" | "control" => "Ctrl".into(),
                "esc" | "escape" => "Esc".into(),
                "pageup" => "PgUp".into(),
                "pagedown" => "PgDn".into(),
                "return" | "enter" => "Enter \u{21b5}".into(),
                _ => {
                    let mut c = p.chars();
                    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
const UNSHIFTED: &str = "`1234567890-=[]\\;',./";
pub const SHIFT: i32 = 0xFFE1;

/// Keysym to type `c` on a US layout, and whether Shift must be held.
/// Holding Shift ourselves avoids the compositor applying it late.
pub fn char_keystroke(c: char) -> (i32, bool) {
    if c.is_ascii_uppercase() {
        return (c.to_ascii_lowercase() as i32, true);
    }
    if let Some(i) = SHIFTED.find(c) {
        return (UNSHIFTED.as_bytes()[i] as i32, true);
    }
    (char_keysym(c), false)
}
