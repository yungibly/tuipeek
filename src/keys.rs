//! Key names. Anything not recognised is an error with a suggestion, because a
//! typo that gets typed into the app as text is far worse than a refusal.

use crate::screen::distance;

const NAMED: [&str; 27] = [
    "Up", "Down", "Left", "Right", "Home", "End", "PageUp", "PageDown", "Insert", "Delete",
    "Backspace", "Tab", "Enter", "Space", "Escape", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8",
    "F9", "F10", "F11", "F12",
];

/// Turn what an agent is likely to write (`ctrl-c`, `C-c`, `^C`, `esc`, `q`)
/// into the terminal library's spelling, or explain what is wrong.
pub fn normalize(key: &str) -> Result<String, String> {
    if key.is_empty() {
        return Err("empty key name".into());
    }
    if key.chars().count() == 1 {
        return Ok(if key == " " { "Space".into() } else { key.into() });
    }
    if let Some(letter) = key.strip_prefix('^').filter(|k| k.chars().count() == 1) {
        return Ok(format!("ctrl+{}", letter.to_lowercase()));
    }
    if let Some(name) = named(key) {
        return Ok(name);
    }
    let mut mods: Vec<&str> = Vec::new();
    let mut rest = key;
    while let Some(at) = rest.char_indices().skip(1).find(|(_, c)| matches!(c, '+' | '-')).map(|(i, _)| i) {
        if at + 1 >= rest.len() {
            break;
        }
        let name = match rest[..at].to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "c" => "ctrl",
            "alt" | "option" | "a" | "m" | "meta" => "alt",
            "shift" | "s" => "shift",
            other => return Err(unknown(key, &format!("unknown modifier \"{other}\"; use ctrl, alt or shift"))),
        };
        mods.push(name);
        rest = &rest[at + 1..];
    }
    let base = if rest.chars().count() == 1 {
        rest.to_string()
    } else {
        named(rest).ok_or_else(|| unknown(key, "nothing was sent"))?
    };
    mods.push(&base);
    Ok(mods.join("+"))
}

fn named(key: &str) -> Option<String> {
    let lower = key.to_ascii_lowercase().replace(['_', '-'], "");
    Some(match lower.as_str() {
        "backtab" | "shifttab" => "shift+Tab".into(),
        "pgup" => "PageUp".into(),
        "pgdn" | "pgdown" => "PageDown".into(),
        "del" => "Delete".into(),
        "ins" => "Insert".into(),
        "bs" => "Backspace".into(),
        "esc" => "Escape".into(),
        // As browsers and other tools call them.
        "arrowup" | "uparrow" => "Up".into(),
        "arrowdown" | "downarrow" => "Down".into(),
        "arrowleft" | "leftarrow" => "Left".into(),
        "arrowright" | "rightarrow" => "Right".into(),
        "return" | "cr" => "Enter".into(),
        _ => NAMED.iter().find(|n| n.eq_ignore_ascii_case(&lower))?.to_string(),
    })
}

fn unknown(key: &str, why: &str) -> String {
    let lower: Vec<char> = key.to_lowercase().chars().collect();
    let close = NAMED
        .iter()
        .map(|n| (distance(&lower, &n.to_lowercase().chars().collect::<Vec<_>>()), n))
        .min()
        .filter(|(d, _)| *d <= 2);
    match close {
        Some((_, name)) => format!("unknown key \"{key}\" ({why}). Did you mean {name}?"),
        None => format!(
            "unknown key \"{key}\" ({why}). To enter text use: tuipeek type \"{key}\". \
             Keys: a single character, Enter, Escape, Tab, Backspace, Space, arrows, Home, End, \
             PageUp, PageDown, Insert, Delete, F1-F12, with ctrl+, alt+, shift+"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn accepts_common_spellings() {
        for (given, want) in [
            ("q", "q"),
            ("+", "+"),
            ("-", "-"),
            ("esc", "Escape"),
            ("down", "Down"),
            ("ctrl-c", "ctrl+c"),
            ("C-c", "ctrl+c"),
            ("^C", "ctrl+c"),
            ("Ctrl+Shift+Left", "ctrl+shift+Left"),
            ("shift-tab", "shift+Tab"),
            ("BackTab", "shift+Tab"),
            ("page-down", "PageDown"),
            ("alt+-", "alt+-"),
        ] {
            assert_eq!(normalize(given).as_deref(), Ok(want), "{given}");
        }
    }

    #[test]
    fn typos_are_refused_with_a_suggestion() {
        assert!(normalize("Dwn").unwrap_err().contains("Did you mean Down?"));
        assert!(normalize("hello").unwrap_err().contains("tuipeek type"));
        assert!(normalize("ctl+c").unwrap_err().contains("unknown modifier"));
    }
}
