//! What the keys do. The user can change all but those that every terminal program shares.

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Something that has a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Does {
    NewLine,
    Quit,
    Mode,
    History,
    Editor,
    Stash,
    PasteImage,
    View,
    OpenAll,
    PageUp,
    PageDown,
    First,
    Latest,
    PreviousMessage,
    NextMessage,
    Resend,
    EditPrompt,
    Repaint,
    Help,
}

/// Its name in the configuration, its keys, and what the help says.
const ALL: &[(Does, &str, &[&str], &str)] = &[
    (Does::NewLine, "new-line", &["shift+enter", "ctrl+j", "alt+enter", "ctrl+enter"], "New line. Also \\ Enter"),
    (Does::Quit, "quit", &["ctrl+d"], "Quit, if nothing is written. Also Ctrl+C twice"),
    (Does::Mode, "mode", &["shift+tab"], "Change the mode"),
    (Does::History, "history", &["ctrl+r"], "Search in earlier prompts. Up shows the last one"),
    (Does::Editor, "editor", &["ctrl+g"], "Write the prompt in $EDITOR"),
    (Does::Stash, "stash", &["ctrl+s"], "Put the draft away and bring it back"),
    (Does::PasteImage, "paste-image", &["ctrl+v"], "Add the image in the clipboard"),
    (Does::View, "view", &["ctrl+t"], "Show an entry on the whole screen, and search in it"),
    (Does::OpenAll, "open-all", &["ctrl+o"], "Open all tool calls. A click opens one"),
    (Does::PageUp, "page-up", &["pageup", "alt+pageup"], "Scroll. The wheel does, too"),
    (Does::PageDown, "page-down", &["pagedown", "alt+pagedown"], "Scroll down"),
    (Does::First, "first", &["ctrl+home"], "First message"),
    (Does::Latest, "latest", &["ctrl+end"], "Latest message"),
    (Does::PreviousMessage, "previous-message", &["alt+up"], "Previous message of yours"),
    (Does::NextMessage, "next-message", &["alt+down"], "Next message of yours"),
    (Does::Resend, "resend", &["alt+r"], "Send a prompt again that did not arrive"),
    (Does::EditPrompt, "edit-prompt", &["alt+e"], "Take it back and edit it"),
    (Does::Repaint, "repaint", &["ctrl+l"], "Draw everything again"),
    (Does::Help, "help", &["f1"], "Show the keys. Also ? if nothing is written"),
];

/// These always mean the same.
const FIXED: &[&str] = &["enter", "esc", "tab", "ctrl+c", "backspace", "up", "down", "left", "right"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Key {
    /// The same key for each way in which a terminal may report it.
    fn of(event: KeyEvent) -> Self {
        let mut modifiers = event.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        let code = match event.code {
            KeyCode::Char(c) if c.is_uppercase() => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::Char(c.to_lowercase().next().unwrap_or(c))
            }
            // Whether Shift is needed for it depends on the keyboard.
            KeyCode::Char(c) if !c.is_alphabetic() => {
                modifiers -= KeyModifiers::SHIFT;
                KeyCode::Char(c)
            }
            KeyCode::BackTab => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::Tab
            }
            code => code,
        };
        Self { code, modifiers }
    }

    fn read(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase();
        // The key may be `+` itself.
        let (modifiers, key) = match text.strip_suffix("++") {
            Some(before) => (before, "+"),
            None => text.rsplit_once('+').filter(|(_, key)| !key.is_empty()).unwrap_or(("", &text)),
        };
        let mut found = KeyModifiers::NONE;
        for modifier in modifiers.split('+').filter(|m| !m.is_empty()) {
            found |= match modifier {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                _ => return None,
            };
        }
        let mut chars = key.chars();
        let code = match (chars.next()?, chars.next()) {
            (c, None) => KeyCode::Char(c),
            ('f', Some(_)) if key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => {
                KeyCode::F(key[1..].parse().ok()?)
            }
            _ => NAMED.iter().find(|(name, _)| *name == key)?.1,
        };
        Some(Self::of(KeyEvent::new(code, found)))
    }
}

const NAMED: &[(&str, KeyCode)] = &[
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("space", KeyCode::Char(' ')),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
];

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (modifier, name) in
            [(KeyModifiers::CONTROL, "Ctrl+"), (KeyModifiers::ALT, "Alt+"), (KeyModifiers::SHIFT, "Shift+")]
        {
            if self.modifiers.contains(modifier) {
                f.write_str(name)?;
            }
        }
        match self.code {
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => write!(f, "{}", c.to_uppercase()),
            KeyCode::F(n) => write!(f, "F{n}"),
            KeyCode::PageUp => f.write_str("PgUp"),
            KeyCode::PageDown => f.write_str("PgDn"),
            code => {
                let name = NAMED.iter().find(|(_, c)| *c == code).map_or("?", |(name, _)| name);
                write!(f, "{}{}", name[..1].to_uppercase(), &name[1..])
            }
        }
    }
}

/// Which key does what.
#[derive(Debug, Clone)]
pub struct Keys(Vec<(Does, Vec<Key>)>);

impl Default for Keys {
    fn default() -> Self {
        let keys = |names: &[&str]| names.iter().filter_map(|k| Key::read(k)).collect();
        Self(ALL.iter().map(|(does, _, names, _)| (*does, keys(names))).collect())
    }
}

impl Keys {
    /// The usual keys, except for those that the user has chosen.
    ///
    /// # Errors
    /// If a name is not known, or a key cannot be used or is used twice. The text says which.
    pub fn new(chosen: &BTreeMap<String, Vec<String>>) -> Result<Self, String> {
        let mut keys = Self::default();
        let mut own = Vec::new();
        for (name, wanted) in chosen {
            let Some((does, ..)) = ALL.iter().find(|(_, n, ..)| n == name) else {
                let known: Vec<_> = ALL.iter().map(|(_, name, ..)| *name).collect();
                return Err(format!("`{name}` has no key. These have one: {}", known.join(", ")));
            };
            let mut read = Vec::new();
            for text in wanted {
                let key = Key::read(text).ok_or_else(|| format!("`{text}` is not a key. Write it like `ctrl+x`"))?;
                let plain = matches!(key.code, KeyCode::Char(_)) && (key.modifiers - KeyModifiers::SHIFT).is_empty();
                if plain || FIXED.iter().any(|f| Key::read(f) == Some(key)) {
                    return Err(format!("`{text}` is needed for something else"));
                }
                if own.contains(&key) {
                    return Err(format!("`{text}` is used twice"));
                }
                own.push(key);
                read.push(key);
            }
            if let Some(entry) = keys.0.iter_mut().find(|(d, _)| d == does) {
                entry.1 = read;
            }
        }
        // What the user has chosen takes a key away from what had it.
        for (does, bound) in &mut keys.0 {
            let is_chosen = ALL.iter().any(|(d, name, ..)| d == does && chosen.contains_key(*name));
            bound.retain(|k| is_chosen || !own.contains(k));
        }
        Ok(keys)
    }

    #[must_use]
    pub fn does(&self, event: KeyEvent) -> Option<Does> {
        let key = Key::of(event);
        self.0.iter().find(|(_, keys)| keys.contains(&key)).map(|(does, _)| *does)
    }

    /// The first key for something, as it is written on a keyboard. Empty if there is none.
    #[must_use]
    pub fn name(&self, does: Does) -> String {
        self.0
            .iter()
            .find(|(d, _)| *d == does)
            .and_then(|(_, keys)| keys.first())
            .map(Key::to_string)
            .unwrap_or_default()
    }

    /// Every key with what it does.
    pub fn help(&self) -> impl Iterator<Item = (String, &'static str)> {
        self.0.iter().zip(ALL).filter(|((_, keys), _)| !keys.is_empty()).map(|((_, keys), (.., what))| {
            let names: Vec<_> = keys.iter().take(2).map(Key::to_string).collect();
            (names.join(", "), *what)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(list: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        list.iter().map(|(n, k)| ((*n).to_owned(), k.iter().map(|k| (*k).to_owned()).collect())).collect()
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn the_usual_keys_are_possible_and_used_once() {
        let keys = Keys::default();
        let all: Vec<Key> = keys.0.iter().flat_map(|(_, k)| k.clone()).collect();
        assert_eq!(all.len(), ALL.iter().map(|(_, _, k, _)| k.len()).sum::<usize>());
        for (n, key) in all.iter().enumerate() {
            assert!(!all[..n].contains(key), "{key}");
            assert_eq!(Key::read(&key.to_string().replace("Pg", "Page").replace("Dn", "Down")), Some(*key), "{key}");
        }
        assert_eq!(keys.does(press(KeyCode::BackTab, KeyModifiers::SHIFT)), Some(Does::Mode));
        assert_eq!(keys.does(press(KeyCode::Char('l'), KeyModifiers::CONTROL)), Some(Does::Repaint));
        assert_eq!(keys.does(press(KeyCode::Char('l'), KeyModifiers::NONE)), None);
    }

    #[test]
    fn a_chosen_key_replaces_the_usual_one() {
        let keys = Keys::new(&chosen(&[("view", &["ctrl+o", "alt+shift+v"]), ("stash", &[])])).unwrap();
        assert_eq!(keys.does(press(KeyCode::Char('o'), KeyModifiers::CONTROL)), Some(Does::View));
        assert_eq!(keys.does(press(KeyCode::Char('V'), KeyModifiers::ALT)), Some(Does::View));
        assert_eq!(keys.does(press(KeyCode::Char('t'), KeyModifiers::CONTROL)), None);
        assert_eq!(keys.does(press(KeyCode::Char('s'), KeyModifiers::CONTROL)), None);
        assert_eq!((keys.name(Does::View).as_str(), keys.name(Does::OpenAll).as_str()), ("Ctrl+O", ""));
    }

    #[test]
    fn a_key_that_cannot_work_is_refused() {
        let wrong: [&[(&str, &[&str])]; 6] = [
            &[("dance", &["f2"])],
            &[("view", &["x"])],
            &[("view", &["ctrl+c"])],
            &[("view", &["hyper+x"])],
            &[("view", &["f2"]), ("help", &["f2"])],
            &[("view", &[""])],
        ];
        for list in wrong {
            assert!(Keys::new(&chosen(list)).is_err(), "{list:?}");
        }
    }
}
