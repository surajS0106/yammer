//! Hotkeys made only of modifier keys, on macOS: one alone (Fn, Right ⌥) or a
//! few together (⌃⌥). The OS's hotkey API doesn't take these, so a listen-only
//! event tap watches the modifiers instead, which needs the same Accessibility
//! permission as pasting. It only listens while one of these hotkeys is set.
//!
//! The same keys are part of ordinary shortcuts (⌥E, Fn+←), so a press counts
//! only after `SETTLE`, and another key soon after calls it off.

use tauri_plugin_global_shortcut::Modifiers;

/// The modifiers of a hotkey, as bits of a macOS event's flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Lone {
    mask: u64,
    /// The bits it's compared on: `SIDES` for one key, left and right apart, or `EITHER` for a few.
    among: u64,
}

const FN: u64 = 0x80_0000;
const SHIFT: u64 = 0x2_0000;
const CONTROL: u64 = 0x4_0000;
const ALT: u64 = 0x8_0000;
const COMMAND: u64 = 0x10_0000;
/// Modifiers whichever side they're on (CGEventFlags).
const EITHER: u64 = FN | SHIFT | CONTROL | ALT | COMMAND;

/// Single keys: the accelerator in settings (a DOM code, or "Fn"), how it's shown, its bit for that side (IOLLEvent.h), and the modifier it is.
const KEYS: [(&str, &str, u64, Modifiers); 9] = [
    ("Fn", "Fn", FN, Modifiers::empty()),
    ("ControlLeft", "Left ⌃", 0x1, Modifiers::CONTROL),
    ("ControlRight", "Right ⌃", 0x2000, Modifiers::CONTROL),
    ("AltLeft", "Left ⌥", 0x20, Modifiers::ALT),
    ("AltRight", "Right ⌥", 0x40, Modifiers::ALT),
    ("MetaLeft", "Left ⌘", 0x8, Modifiers::SUPER),
    ("MetaRight", "Right ⌘", 0x10, Modifiers::SUPER),
    ("ShiftLeft", "Left ⇧", 0x2, Modifiers::SHIFT),
    ("ShiftRight", "Right ⇧", 0x4, Modifiers::SHIFT),
];
const SIDES: u64 = FN | 0x207f;

fn single(accelerator: &str) -> Option<&'static (&'static str, &'static str, u64, Modifiers)> {
    KEYS.iter().find(|k| k.0.eq_ignore_ascii_case(accelerator.trim()))
}

impl Lone {
    /// The modifier keys `accelerator` names, if it's nothing else. Always `None` off macOS.
    pub fn parse(accelerator: &str) -> Option<Lone> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        if let Some(key) = single(accelerator) {
            return Some(Lone { mask: key.2, among: SIDES });
        }
        let mut mask = 0;
        for part in accelerator.split('+') {
            mask |= match part.trim().to_ascii_lowercase().as_str() {
                "fn" => FN,
                "shift" => SHIFT,
                "control" | "ctrl" => CONTROL,
                "alt" | "option" => ALT,
                "commandorcontrol" | "cmdorctrl" | "command" | "cmd" | "super" | "meta" => COMMAND,
                _ => return None,
            };
        }
        Some(Lone { mask, among: EITHER })
    }

    /// How a single key is shown ("Right ⌥").
    pub fn label(accelerator: &str) -> Option<&'static str> {
        single(accelerator).filter(|_| cfg!(target_os = "macos")).map(|k| k.1)
    }

    /// The modifiers held while pressing it.
    pub fn modifiers(self) -> Modifiers {
        if self.among == SIDES {
            return KEYS.iter().find(|k| k.2 == self.mask).map_or(Modifiers::empty(), |k| k.3);
        }
        [(SHIFT, Modifiers::SHIFT), (CONTROL, Modifiers::CONTROL), (ALT, Modifiers::ALT), (COMMAND, Modifiers::SUPER)]
            .into_iter()
            .filter(|(bit, _)| self.mask & bit != 0)
            .fold(Modifiers::empty(), |all, (_, m)| all | m)
    }
}

/// What a lone hotkey did.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Down,
    Up,
    /// Another key was pressed with it, so it was part of a shortcut.
    CalledOff,
}

#[cfg(target_os = "macos")]
pub use mac::{listen, watch_fn};

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::ptr::{null, NonNull};
    use std::sync::{mpsc, Mutex};
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};
    use tauri::{AppHandle, Emitter};

    use super::{Lone, Press, EITHER, SIDES};

    /// How long the key is held before it counts, so a quick ⌥E does nothing.
    const SETTLE: Duration = Duration::from_millis(120);
    /// Another key within this long of it counting means a slower shortcut.
    /// Later than that it's a stray key during a dictation, which carries on.
    const CHORD: Duration = Duration::from_millis(600);

    #[derive(Debug, Clone, Copy)]
    enum Stage {
        /// Down, but not for `SETTLE` yet.
        Pending,
        /// Counted as pressed since then.
        Pressed(Instant),
        /// Turned out to be part of a shortcut: ignored until let go.
        Spent,
    }

    /// Works out presses from the events. Pure, so it can be tested.
    #[derive(Default)]
    struct Machine {
        keys: Vec<Lone>,
        held: Option<(Lone, Stage)>,
        /// The modifiers down at the last change.
        down: u64,
        /// Counts holds, so a `SETTLE` timer only speaks for its own.
        hold: u64,
    }

    impl Machine {
        /// The modifiers changed. True when a hold began and needs a `settle` after `SETTLE`.
        fn flags(&mut self, flags: u64, now: Instant, out: &mut Vec<(Lone, Press)>) -> bool {
            let modifiers = flags & (EITHER | SIDES);
            let added = modifiers & !std::mem::replace(&mut self.down, modifiers) != 0;
            if let Some((key, stage)) = self.held {
                if modifiers & key.mask != key.mask {
                    self.held = None;
                    match stage {
                        Stage::Pending => out.extend([(key, Press::Down), (key, Press::Up)]),
                        Stage::Pressed(_) => out.push((key, Press::Up)),
                        Stage::Spent => {}
                    }
                } else if modifiers & key.among != key.mask {
                    self.other(now, out);
                }
            }
            // Only as a key goes down: letting go of ⇧ in ⌃⌥⇧ isn't pressing ⌃⌥. One more
            // key can turn a hotkey into another's (Fn into Fn+⌃).
            if !added || !matches!(self.held, None | Some((_, Stage::Spent))) {
                return false;
            }
            let Some(key) = self.keys.iter().find(|k| modifiers & k.among == k.mask) else { return false };
            self.held = Some((*key, Stage::Pending));
            self.hold += 1;
            true
        }

        /// Another key or a mouse button went down.
        fn other(&mut self, now: Instant, out: &mut Vec<(Lone, Press)>) {
            let Some((key, stage)) = &mut self.held else { return };
            match *stage {
                Stage::Pending => *stage = Stage::Spent,
                Stage::Pressed(at) if now.duration_since(at) < CHORD => {
                    *stage = Stage::Spent;
                    out.push((*key, Press::CalledOff));
                }
                _ => {}
            }
        }

        /// `SETTLE` has passed since `hold` began.
        fn settle(&mut self, hold: u64, now: Instant, out: &mut Vec<(Lone, Press)>) {
            if let Some((key, stage @ Stage::Pending)) = &mut self.held {
                if self.hold == hold {
                    *stage = Stage::Pressed(now);
                    out.push((*key, Press::Down));
                }
            }
        }
    }

    static MACHINE: Mutex<Machine> = Mutex::new(Machine { keys: Vec::new(), held: None, down: 0, hold: 0 });
    /// The running event tap, as an address (a CFMachPortRef isn't Send).
    static TAP: Mutex<Option<usize>> = Mutex::new(None);

    type Ref = *const c_void;
    type Callback = extern "C" fn(Ref, u32, Ref, *mut c_void) -> Ref;

    const SESSION_TAP: u32 = 1;
    const HEAD_INSERT: u32 = 0;
    const LISTEN_ONLY: u32 = 1;
    const LEFT_MOUSE_DOWN: u32 = 1;
    const RIGHT_MOUSE_DOWN: u32 = 3;
    const KEY_DOWN: u32 = 10;
    const FLAGS_CHANGED: u32 = 12;
    const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const SOURCE_PID_FIELD: u32 = 41;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventTapCreate(tap: u32, place: u32, options: u32, events: u64, callback: Callback, info: *mut c_void) -> Ref;
        fn CGEventTapEnable(tap: Ref, enable: bool);
        fn CGEventTapIsEnabled(tap: Ref) -> bool;
        fn CGEventGetFlags(event: Ref) -> u64;
        fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: Ref;
        fn CFMachPortCreateRunLoopSource(allocator: Ref, port: Ref, order: isize) -> Ref;
        fn CFMachPortInvalidate(port: Ref);
        fn CFRunLoopGetCurrent() -> Ref;
        fn CFRunLoopAddSource(run_loop: Ref, source: Ref, mode: Ref);
        fn CFRunLoopRun();
        fn CFRelease(cf: Ref);
    }

    /// Listen for `keys` from now on (none to stop). False if macOS won't allow it.
    pub fn listen(app: &AppHandle, keys: Vec<Lone>) -> bool {
        let wanted = !keys.is_empty();
        {
            let mut machine = MACHINE.lock().unwrap();
            machine.keys = keys;
            machine.held = None;
        }
        let mut tap = TAP.lock().unwrap();
        if let Some(port) = *tap {
            let port = port as Ref;
            unsafe { CGEventTapEnable(port, wanted) };
            if !wanted || unsafe { CGEventTapIsEnabled(port) } {
                return true;
            }
            // The permission was taken away since; a tap doesn't come back from that.
            // Invalidating it leaves its thread's run loop with nothing to do, so it ends.
            unsafe { CFMachPortInvalidate(port) };
            *tap = None;
        }
        if !wanted {
            return true;
        }
        // Without this check, creating one makes macOS ask for Input Monitoring.
        if !crate::platform::accessibility_trusted() {
            return false;
        }
        *tap = start(app);
        tap.is_some()
    }

    /// Create the tap on its own thread, which then runs it.
    fn start(app: &AppHandle) -> Option<usize> {
        let (tx, rx) = mpsc::channel();
        let app = app.clone();
        std::thread::spawn(move || unsafe {
            let info = Box::into_raw(Box::new(app));
            let events = [LEFT_MOUSE_DOWN, RIGHT_MOUSE_DOWN, KEY_DOWN, FLAGS_CHANGED].iter().fold(0, |mask, e| mask | 1u64 << e);
            let port = CGEventTapCreate(SESSION_TAP, HEAD_INSERT, LISTEN_ONLY, events, on_event, info.cast());
            if port.is_null() {
                drop(Box::from_raw(info));
                let _ = tx.send(None);
                return;
            }
            let source = CFMachPortCreateRunLoopSource(null(), port, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
            CFRelease(source);
            let _ = tx.send(Some(port as usize));
            // `info` and `port` live as long as the app: the callback and TAP use them.
            CFRunLoopRun();
        });
        rx.recv().ok().flatten()
    }

    extern "C" fn on_event(_proxy: Ref, kind: u32, event: Ref, info: *mut c_void) -> Ref {
        let app = unsafe { &*(info as *const AppHandle) };
        if kind == DISABLED_BY_TIMEOUT {
            if let Some(port) = *TAP.lock().unwrap() {
                unsafe { CGEventTapEnable(port as Ref, true) };
            }
            return event;
        }
        // Yammer's own keystrokes (the paste, and copying the selection for an edit) aren't the user's.
        if event.is_null() || unsafe { CGEventGetIntegerValueField(event, SOURCE_PID_FIELD) } == i64::from(std::process::id()) {
            return event;
        }
        let mut out = Vec::new();
        {
            let mut machine = MACHINE.lock().unwrap();
            match kind {
                FLAGS_CHANGED => {
                    let flags = unsafe { CGEventGetFlags(event) };
                    if machine.flags(flags, Instant::now(), &mut out) {
                        settle_later(app.clone(), machine.hold);
                    }
                }
                KEY_DOWN | LEFT_MOUSE_DOWN | RIGHT_MOUSE_DOWN => machine.other(Instant::now(), &mut out),
                _ => {}
            }
        }
        report(app, out);
        event
    }

    fn settle_later(app: AppHandle, hold: u64) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(SETTLE).await;
            let mut out = Vec::new();
            MACHINE.lock().unwrap().settle(hold, Instant::now(), &mut out);
            report(&app, out);
        });
    }

    fn report(app: &AppHandle, presses: Vec<(Lone, Press)>) {
        for (key, press) in presses {
            crate::hotkey::on_lone(app, key, press);
        }
    }

    /// Tell the UI as Fn goes down and up in Yammer's own windows (`fn-key`):
    /// the webview never reports Fn, so the hotkey recorder can't see it. Needs
    /// no permission. Call on the main thread, once.
    pub fn watch_fn(app: &AppHandle) {
        let app = app.clone();
        let block = RcBlock::new(move |event: NonNull<NSEvent>| {
            let e = unsafe { event.as_ref() };
            if e.keyCode() == 63 {
                let _ = app.emit("fn-key", e.modifierFlags().contains(NSEventModifierFlags::Function));
            }
            event.as_ptr()
        });
        if let Some(monitor) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &block) } {
            std::mem::forget(monitor);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::{ALT, CONTROL, FN};
        use super::*;

        fn key(name: &str) -> Lone {
            Lone::parse(name).unwrap()
        }

        fn machine(name: &str) -> Machine {
            Machine { keys: vec![key(name)], ..Machine::default() }
        }

        #[test]
        fn holds_and_taps() {
            let (mut m, now, mut out, k) = (machine("Fn"), Instant::now(), vec![], key("Fn"));
            assert!(m.flags(FN | 0x100, now, &mut out));
            m.settle(m.hold, now, &mut out);
            assert_eq!(out, [(k, Press::Down)]);
            m.other(now + CHORD, &mut out); // a stray key mid-dictation
            m.flags(0x100, now, &mut out);
            assert_eq!(out, [(k, Press::Down), (k, Press::Up)]);

            out.clear();
            m.flags(FN, now, &mut out);
            let hold = m.hold;
            m.flags(0, now, &mut out);
            m.settle(hold, now, &mut out);
            assert_eq!(out, [(k, Press::Down), (k, Press::Up)]);
        }

        #[test]
        fn shortcuts_dont_count() {
            let (mut m, now, mut out, k) = (machine("AltRight"), Instant::now(), vec![], key("AltRight"));
            // ⌥E, quickly: nothing.
            m.flags(k.mask, now, &mut out);
            m.other(now, &mut out);
            m.settle(m.hold, now, &mut out);
            m.flags(0, now, &mut out);
            // ⌘ first, then ⌥; and the other ⌥.
            m.flags(k.mask | 0x8, now, &mut out);
            m.flags(0x20, now, &mut out);
            assert!(out.is_empty(), "{out:?}");
            // ⌥, then ⇧ a bit later: called off, and letting go does nothing.
            m.flags(k.mask, now, &mut out);
            m.settle(m.hold, now, &mut out);
            m.flags(k.mask | 0x2, now, &mut out);
            m.flags(k.mask, now, &mut out);
            m.flags(0, now, &mut out);
            assert_eq!(out, [(k, Press::Down), (k, Press::CalledOff)]);
        }

        #[test]
        fn modifiers_together() {
            let (pair, only) = (key("Control+Alt"), key("Fn"));
            let (mut m, now, mut out) = (Machine { keys: vec![only, pair, key("Fn+Control")], ..Machine::default() }, Instant::now(), vec![]);
            m.flags(CONTROL | 0x1, now, &mut out);
            assert!(m.flags(CONTROL | 0x1 | ALT | 0x40, now, &mut out));
            m.settle(m.hold, now, &mut out);
            m.flags(ALT | 0x40, now, &mut out);
            m.flags(0, now, &mut out);
            assert_eq!(out, [(pair, Press::Down), (pair, Press::Up)]);
            // ⌃⌥⇧ is something else, and so is what's left as it's let go.
            out.clear();
            m.flags(CONTROL | ALT | 0x2_0000, now, &mut out);
            m.flags(CONTROL | ALT, now, &mut out);
            m.flags(0, now, &mut out);
            assert!(out.is_empty(), "{out:?}");
            // Fn then ⌃ is Fn+⌃, not Fn.
            m.flags(FN, now, &mut out);
            assert!(m.flags(FN | CONTROL | 0x1, now, &mut out));
            m.settle(m.hold, now, &mut out);
            assert_eq!(out, [(key("Fn+Control"), Press::Down)]);
            assert!(Lone::parse("Alt+Space").is_none() && Lone::parse("Alt+F5").is_none());
        }
    }
}
