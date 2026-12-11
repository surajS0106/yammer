//! The global hotkeys: dictation, editing the selection by voice, one for
//! each transform that has its own, and starting or stopping a meeting
//! transcript, plus Esc (registered only while recording) to cancel. The
//! handler only forwards events to the dictation task or the meeting; it may
//! run on the main thread, which registering a shortcut blocks on. A modifier
//! key on its own goes through `lone` instead.

use std::str::FromStr;
use std::sync::Mutex;

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutEvent, ShortcutState};
use voice_core::Settings;

use crate::dictation::{Dictation, Input, Mode};
use crate::error::{AppError, AppResult};
use crate::lone::Lone;
#[cfg(target_os = "macos")]
use crate::lone::Press;
use crate::{gnome, meeting};

/// What's pressed: a shortcut the OS can register, or modifier keys alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Shortcut(Shortcut),
    Lone(Lone),
}

/// What a hotkey does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Record a dictation (held, or tapped to latch).
    Dictation(Mode),
    /// Start a meeting transcript, or stop the one in progress.
    Meeting,
}

#[derive(Default)]
pub struct Hotkey {
    /// The registered shortcuts and what each starts.
    current: Mutex<Vec<(Key, Action)>>,
    /// Why a configured hotkey couldn't be registered, for the UI.
    pub error: Mutex<Option<String>>,
}

fn escape() -> Shortcut {
    Shortcut::new(None, Code::Escape)
}

pub fn parse(accelerator: &str) -> AppResult<Shortcut> {
    Shortcut::from_str(accelerator).map_err(|e| {
        eprintln!("{accelerator}: {e}");
        AppError::Invalid(format!("“{accelerator}” isn't a shortcut Yammer can use. Pick another."))
    })
}

/// The modifiers held down while pressing `accelerator`.
pub fn modifiers(accelerator: &str) -> Modifiers {
    match Lone::parse(accelerator) {
        Some(lone) => lone.modifiers(),
        None => parse(accelerator).map_or(Modifiers::empty(), |s| s.mods),
    }
}

/// A configured hotkey: its accelerator, what it starts, and its name in errors.
pub struct Binding {
    pub accelerator: String,
    pub action: Action,
    pub name: String,
}

/// Every hotkey `settings` asks for. The dictation hotkey comes first.
pub fn bindings(settings: &Settings) -> Vec<Binding> {
    let dictate = |mode| Action::Dictation(mode);
    let mut list = vec![Binding { accelerator: settings.hotkey.clone(), action: dictate(Mode::Dictate), name: "dictation".into() }];
    if !settings.edit_hotkey.trim().is_empty() {
        list.push(Binding { accelerator: settings.edit_hotkey.clone(), action: dictate(Mode::Edit), name: "editing by voice".into() });
    }
    for t in settings.transforms.iter().filter(|t| !t.hotkey.trim().is_empty()) {
        list.push(Binding {
            accelerator: t.hotkey.clone(),
            action: dictate(Mode::Transform(t.id.clone())),
            name: format!("the {} transform", t.name),
        });
    }
    if !settings.meeting.hotkey.trim().is_empty() {
        list.push(Binding { accelerator: settings.meeting.hotkey.clone(), action: Action::Meeting, name: "meeting transcripts".into() });
    }
    list
}

pub fn on_event(app: &AppHandle, shortcut: &Shortcut, event: ShortcutEvent) {
    let dictation = app.state::<Dictation>();
    if *shortcut == escape() {
        if event.state == ShortcutState::Pressed {
            dictation.send(Input::Cancel);
        }
        return;
    }
    let action = app
        .state::<Hotkey>()
        .current
        .lock()
        .unwrap()
        .iter()
        .find(|(k, _)| *k == Key::Shortcut(*shortcut))
        .map(|(_, a)| a.clone());
    match (action, event.state) {
        (Some(Action::Dictation(mode)), ShortcutState::Pressed) => dictation.send(Input::Down(mode)),
        (Some(Action::Dictation(mode)), ShortcutState::Released) => dictation.send(Input::Up(mode)),
        (Some(Action::Meeting), ShortcutState::Pressed) => meeting::toggle(app),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
pub fn on_lone(app: &AppHandle, key: Lone, press: Press) {
    let action = app.state::<Hotkey>().current.lock().unwrap().iter().find(|(k, _)| *k == Key::Lone(key)).map(|(_, a)| a.clone());
    let dictation = app.state::<Dictation>();
    match (action, press) {
        (Some(Action::Dictation(mode)), Press::Down) => dictation.send(Input::Down(mode)),
        (Some(Action::Dictation(mode)), Press::Up) => dictation.send(Input::Up(mode)),
        (Some(Action::Dictation(mode)), Press::CalledOff) => dictation.send(Input::CallOff(mode)),
        // As it's let go, when it's sure not to be the start of a shortcut.
        (Some(Action::Meeting), Press::Up) => meeting::toggle(app),
        _ => {}
    }
}

/// The key each binding means, refusing the same one twice.
fn parse_all(list: &[Binding]) -> AppResult<Vec<Key>> {
    let mut keys: Vec<Key> = Vec::new();
    for b in list {
        let key = match Lone::parse(&b.accelerator) {
            Some(lone) => Key::Lone(lone),
            None => Key::Shortcut(parse(&b.accelerator)?),
        };
        if let Some(j) = keys.iter().position(|k| *k == key) {
            return Err(AppError::Invalid(format!("{} is already the hotkey for {}.", display(&b.accelerator), list[j].name)));
        }
        if key == Key::Shortcut(escape()) {
            return Err(AppError::Invalid("Esc cancels a dictation, so it can't be a hotkey.".into()));
        }
        keys.push(key);
    }
    Ok(keys)
}

/// Make `settings`' hotkeys the registered ones, replacing the previous set.
/// On an error the ones that could be registered stay registered.
pub fn register(app: &AppHandle, settings: &Settings) -> AppResult<()> {
    let list = bindings(settings);
    let state = app.state::<Hotkey>();
    let mut current = state.current.lock().unwrap();
    release(app, &mut current);
    let result = parse_all(&list).and_then(|keys| {
        if gnome::available() {
            let entries: Vec<_> = list
                .iter()
                .zip(&keys)
                .filter_map(|(b, k)| match k {
                    Key::Shortcut(s) => Some((s, &b.action)),
                    Key::Lone(_) => None,
                })
                .collect();
            gnome::bind(&entries)
                .map_err(AppError::because("Couldn't add the hotkeys as GNOME shortcuts. Check that GNOME Settings works, then try again."))?;
            current.extend(keys.into_iter().zip(list.iter().map(|b| b.action.clone())));
            return Ok(());
        }
        let mut first_error = None;
        for (key, b) in keys.into_iter().zip(&list) {
            let Key::Shortcut(shortcut) = key else {
                current.push((key, b.action.clone()));
                continue;
            };
            match app.global_shortcut().register(shortcut) {
                Ok(()) => current.push((key, b.action.clone())),
                Err(e) => {
                    first_error.get_or_insert_with(|| {
                        AppError::Invalid(format!(
                            "Couldn't use {} as the hotkey for {} ({e}). Another app may already be using it.",
                            display(&b.accelerator),
                            b.name
                        ))
                    });
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let lone = lone_keys(&current);
            if !lone.is_empty() && !crate::lone::listen(app, lone) {
                current.retain(|(k, _)| matches!(k, Key::Shortcut(_)));
                first_error.get_or_insert_with(|| {
                    AppError::Invalid(
                        "To use Fn or other modifier keys as a hotkey, turn on Yammer in System Settings → Privacy & Security → Accessibility."
                            .into(),
                    )
                });
            }
        }
        first_error.map_or(Ok(()), Err)
    });
    *state.error.lock().unwrap() = result.as_ref().err().map(|e| e.to_string());
    result
}

/// Stop listening for the registered hotkeys.
fn release(app: &AppHandle, current: &mut Vec<(Key, Action)>) {
    for (old, _) in current.drain(..) {
        if let Key::Shortcut(s) = old {
            let _ = app.global_shortcut().unregister(s);
        }
    }
    #[cfg(target_os = "macos")]
    crate::lone::listen(app, vec![]);
}

#[cfg(target_os = "macos")]
fn lone_keys(current: &[(Key, Action)]) -> Vec<Lone> {
    current
        .iter()
        .filter_map(|(k, _)| match k {
            Key::Lone(k) => Some(*k),
            Key::Shortcut(_) => None,
        })
        .collect()
}

/// Yammer started without Accessibility, which a lone key needs: register it
/// once the user turns that on.
#[cfg(target_os = "macos")]
pub fn register_once_trusted(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        let settings = app.state::<crate::state::AppState>().settings();
        if !bindings(&settings).iter().any(|b| Lone::parse(&b.accelerator).is_some()) {
            return;
        }
        if crate::platform::accessibility_trusted() {
            if let Err(e) = register(&app, &settings) {
                eprintln!("{e}");
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

/// Whether `a` and `b` ask for the same hotkeys, so nothing needs re-registering.
pub fn same(a: &Settings, b: &Settings) -> bool {
    let key = |s: &Settings| bindings(s).into_iter().map(|b| (b.accelerator, b.action)).collect::<Vec<_>>();
    key(a) == key(b)
}

/// Release the hotkeys (while the UI records a new one) or take them back.
pub fn suspend(app: &AppHandle, suspended: bool, settings: &Settings) -> AppResult<()> {
    if suspended && gnome::available() {
        gnome::unbind().map_err(AppError::Invalid)
    } else if suspended {
        release(app, &mut app.state::<Hotkey>().current.lock().unwrap());
        Ok(())
    } else {
        register(app, settings)
    }
}

pub fn set_escape(app: &AppHandle, on: bool) {
    if gnome::available() {
        return gnome::set_cancel(on);
    }
    let gs = app.global_shortcut();
    if on {
        if !gs.is_registered(escape()) {
            let _ = gs.register(escape());
        }
    } else if gs.is_registered(escape()) {
        let _ = gs.unregister(escape());
    }
}

/// "CommandOrControl+Shift+Space" → "Ctrl+Shift+Space" (or "⌘⇧Space" on macOS).
pub fn display(accelerator: &str) -> String {
    if let Some(label) = Lone::label(accelerator) {
        return label.into();
    }
    let mac = cfg!(target_os = "macos");
    let parts: Vec<String> = accelerator
        .split('+')
        .map(|p| {
            let lower = p.trim().to_ascii_lowercase();
            match lower.as_str() {
                "commandorcontrol" | "cmdorctrl" | "commandorctrl" | "cmdorcontrol" => if mac { "⌘" } else { "Ctrl" }.into(),
                "control" | "ctrl" => if mac { "⌃" } else { "Ctrl" }.into(),
                "command" | "cmd" | "super" | "meta" => if mac { "⌘" } else { "Win" }.into(),
                "shift" => if mac { "⇧" } else { "Shift" }.into(),
                "alt" | "option" => if mac { "⌥" } else { "Alt" }.into(),
                _ => {
                    // DOM-style codes ("KeyA", "Digit1") read better as the key itself.
                    let p = p.trim();
                    match p.strip_prefix("Key").or_else(|| p.strip_prefix("Digit")) {
                        Some(rest) if rest.len() == 1 => rest.to_string(),
                        _ => p.to_string(),
                    }
                }
            }
        })
        .collect();
    parts.join(if mac { "" } else { "+" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_hotkey() {
        assert!(parse(voice_core::settings::default_hotkey()).is_ok());
        assert!(parse("Alt+F9").is_ok());
        assert!(parse("Nope+Nope").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn takes_one_key_alone() {
        let s = Settings { hotkey: "Fn".into(), edit_hotkey: "AltRight".into(), ..Settings::default() };
        assert!(parse_all(&bindings(&s)).is_ok());
        assert_eq!((display("Fn"), display("AltRight")), ("Fn".into(), "Right ⌥".into()));
        assert_eq!(modifiers("AltRight"), Modifiers::ALT);
        let twice = Settings { edit_hotkey: "Fn".into(), ..s };
        assert!(parse_all(&bindings(&twice)).is_err());
    }

    #[test]
    fn displays_accelerators() {
        let shown = display("CommandOrControl+Shift+Space");
        if cfg!(target_os = "macos") {
            assert_eq!(shown, "⌘⇧Space");
        } else {
            assert_eq!(shown, "Ctrl+Shift+Space");
        }
    }

    #[test]
    fn lists_every_hotkey_and_refuses_repeats() {
        let mut s = Settings { edit_hotkey: "Alt+KeyE".into(), ..Settings::default() };
        s.transforms[1].hotkey = "Alt+KeyB".into();
        s.meeting.hotkey = "Alt+KeyM".into();
        let list = bindings(&s);
        let actions: Vec<_> = list.iter().map(|b| b.action.clone()).collect();
        let d = Action::Dictation;
        assert_eq!(actions, [d(Mode::Dictate), d(Mode::Edit), d(Mode::Transform("bullets".into())), Action::Meeting]);
        assert!(parse_all(&list).is_ok());

        s.meeting.hotkey = "Alt+KeyB".into();
        let err = parse_all(&bindings(&s)).unwrap_err().to_string();
        assert!(err.contains("the Bullet points transform"), "{err}");
        s.meeting.hotkey.clear();

        s.transforms[1].hotkey = "Alt+KeyE".into();
        let err = parse_all(&bindings(&s)).unwrap_err().to_string();
        assert!(err.contains("editing by voice"), "{err}");
        assert!(!same(&s, &Settings::default()) && same(&s, &s.clone()));
    }
}
