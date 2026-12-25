//! Keys that start, stop and pause a recording, or take a screenshot, while another app is in front.
//!
//! Off by default. Nothing is registered and no thread runs until the user switches them on, and
//! switching them off undoes all of it. Only the chosen combinations are ever reported to this
//! app. Windows, macOS and X11 register them with the system; on Wayland the desktop's shortcut
//! service (XDG portal) does, and there the user confirms them in a system dialog.

use std::sync::{Mutex, OnceLock};

use anyhow::{Result, anyhow, bail};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, Key, Modifiers};
use global_hotkey::hotkey::{Code, HotKey, Modifiers as Mods};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::i18n::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Start a recording, or stop the running one.
    Record,
    Pause,
    /// Take a screenshot.
    Shot,
}

/// True when windows of this app are shown by a Wayland compositor (the choice winit makes too).
pub fn is_wayland() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    cfg!(target_os = "linux") && (set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"))
}

/// A key with its modifiers.
#[derive(Clone, Debug, PartialEq)]
pub struct Combo {
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// Cmd, on macOS only.
    cmd: bool,
    /// What is printed on the key.
    key: Key,
    /// Its place on the keyboard, which is what macOS registers.
    place: Key,
}

impl Combo {
    pub fn default_record() -> Self {
        Self { ctrl: true, alt: true, shift: false, cmd: false, key: Key::R, place: Key::R }
    }
    pub fn default_pause() -> Self {
        Self { key: Key::P, place: Key::P, ..Self::default_record() }
    }
    pub fn default_shot() -> Self {
        Self { key: Key::S, place: Key::S, ..Self::default_record() }
    }

    /// From a key press. `None` when it would get in the way of normal typing.
    pub fn from_press(key: Key, place: Option<Key>, m: Modifiers) -> Option<Self> {
        let combo = Self {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            cmd: m.mac_cmd,
            key,
            place: place.filter(|p| code(*p).is_some()).unwrap_or(key),
        };
        let free = combo.ctrl || combo.alt || combo.cmd || is_function_key(key);
        (free && code(key).is_some()).then_some(combo)
    }

    /// For people, e.g. `Ctrl+Alt+R`.
    pub fn label(&self) -> String {
        let mac = cfg!(target_os = "macos");
        let names = [
            (self.ctrl, t("Ctrl")),
            (self.alt, if mac { "Option" } else { "Alt" }),
            (self.shift, t("Shift")),
            (self.cmd, "Cmd"),
        ];
        names.iter().filter(|(on, _)| *on).map(|(_, n)| format!("{n}+")).collect::<String>() + self.key.name()
    }

    /// For the settings file.
    pub fn key(&self) -> String {
        let names = [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+"), (self.cmd, "Cmd+")];
        let mut s: String = names.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        s += self.key.name();
        if self.place != self.key {
            s = format!("{s}@{}", self.place.name());
        }
        s
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (combo, place) = s.split_once('@').map_or((s, None), |(c, p)| (c, Some(p)));
        let mut parts = combo.split('+').rev();
        let key = Key::from_name(parts.next()?)?;
        let mut m = Modifiers::NONE;
        for p in parts {
            match p {
                "Ctrl" => m.ctrl = true,
                "Alt" => m.alt = true,
                "Shift" => m.shift = true,
                "Cmd" => m.mac_cmd = true,
                _ => return None,
            }
        }
        Self::from_press(key, place.and_then(Key::from_name), m)
    }

    fn hotkey(&self) -> Option<HotKey> {
        let mut mods = Mods::empty();
        mods.set(Mods::CONTROL, self.ctrl);
        mods.set(Mods::ALT, self.alt);
        mods.set(Mods::SHIFT, self.shift);
        mods.set(Mods::META, self.cmd);
        let key = if cfg!(target_os = "macos") { self.place } else { self.key };
        Some(HotKey::new(Some(mods), code(key)?))
    }

    /// In the notation of the XDG shortcuts specification.
    #[cfg(target_os = "linux")]
    fn trigger(&self) -> String {
        let names = [(self.ctrl, "CTRL+"), (self.alt, "ALT+"), (self.shift, "SHIFT+")];
        let mods: String = names.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        mods + &self.key.name().to_lowercase()
    }
}

fn is_function_key(key: Key) -> bool {
    let name = key.name();
    name.len() > 1 && name.starts_with('F') && name[1..].parse::<u8>().is_ok()
}

/// Letters, digits and function keys: they exist on every keyboard and system.
fn code(key: Key) -> Option<Code> {
    let name = key.name();
    let code = match name.as_bytes() {
        [b'A'..=b'Z'] => format!("Key{name}"),
        [b'0'..=b'9'] => format!("Digit{name}"),
        _ if is_function_key(key) => name.to_string(),
        _ => return None,
    };
    code.parse().ok()
}

/// Registered hotkeys; dropping this gives them back.
pub struct Hotkeys {
    _backend: Backend,
    events: Receiver<Action>,
    /// Problems and the keys the system settled on, reported later (Wayland).
    #[cfg(target_os = "linux")]
    pub news: Receiver<Result<String>>,
}

#[allow(dead_code)] // held only for their Drop
enum Backend {
    Native(Native),
    #[cfg(target_os = "linux")]
    Portal(portal::Shortcuts),
}

impl Hotkeys {
    /// Must run on the GUI thread, whose event loop delivers the keys on Windows and macOS.
    pub fn register(ctx: &egui::Context, wanted: &[(Action, Combo)]) -> Result<Self> {
        let twice = |i: usize| wanted[..i].iter().any(|(_, c)| c.hotkey() == wanted[i].1.hotkey());
        if (0..wanted.len()).any(twice) {
            bail!("Two hotkeys use the same keys");
        }
        let (tx, events) = unbounded();
        #[cfg(target_os = "linux")]
        {
            let (news_tx, news) = unbounded();
            let backend = if is_wayland() {
                Backend::Portal(portal::Shortcuts::bind(ctx, wanted.iter().map(|(a, c)| (*a, c.trigger())).collect(), tx, news_tx))
            } else {
                Backend::Native(Native::register(ctx, wanted, tx)?)
            };
            Ok(Self { _backend: backend, events, news })
        }
        #[cfg(not(target_os = "linux"))]
        Ok(Self { _backend: Backend::Native(Native::register(ctx, wanted, tx)?), events })
    }

    pub fn pressed(&self) -> Option<Action> {
        self.events.try_recv().ok()
    }
}

/// Where key presses go while hotkeys are registered.
struct Target {
    ids: Vec<(u32, Action)>,
    tx: Sender<Action>,
    ctx: egui::Context,
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);

/// The library takes one handler for the lifetime of the program.
fn handle_events_once() {
    static SET: OnceLock<()> = OnceLock::new();
    SET.get_or_init(|| {
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state != HotKeyState::Pressed {
                return;
            }
            if let Some(t) = &*TARGET.lock().unwrap()
                && let Some((_, action)) = t.ids.iter().find(|(id, _)| *id == e.id)
            {
                let _ = t.tx.send(*action);
                t.ctx.request_repaint();
            }
        }));
    });
}

struct Native {
    manager: GlobalHotKeyManager,
    keys: Vec<HotKey>,
}

impl Native {
    fn register(ctx: &egui::Context, wanted: &[(Action, Combo)], tx: Sender<Action>) -> Result<Self> {
        handle_events_once();
        let manager = GlobalHotKeyManager::new().map_err(|_| anyhow!("This system does not allow hotkeys"))?;
        // Dropped on an error, which gives back what was registered so far.
        let mut this = Self { manager, keys: Vec::new() };
        let mut ids = Vec::new();
        for (action, combo) in wanted {
            let key = combo.hotkey().ok_or_else(|| anyhow!("This key cannot be used"))?;
            if this.manager.register(key).is_err() {
                bail!("{} is already taken by another app. Choose other keys.", combo.label());
            }
            this.keys.push(key);
            ids.push((key.id(), *action));
        }
        *TARGET.lock().unwrap() = Some(Target { ids, tx, ctx: ctx.clone() });
        Ok(this)
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        *TARGET.lock().unwrap() = None;
        for k in &self.keys {
            let _ = self.manager.unregister(*k);
        }
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Poll;
    use std::thread::{self, JoinHandle};

    use anyhow::{Result, anyhow, bail};
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    use crossbeam_channel::Sender;
    use eframe::egui;
    use futures_util::Stream;

    use super::Action;
    use crate::app::block_on;

    /// The name under which the desktop keeps the keys, and what it shows for them.
    fn describe(action: Action) -> (&'static str, &'static str) {
        match action {
            Action::Record => ("record", crate::i18n::t("Start or stop recording")),
            Action::Pause => ("pause", crate::i18n::t("Pause or resume recording")),
            Action::Shot => ("screenshot", crate::i18n::t("Take a screenshot")),
        }
    }

    /// Shortcuts held by the desktop for as long as this lives.
    pub struct Shortcuts {
        stop: Arc<AtomicBool>,
        thread: JoinHandle<()>,
    }

    impl Shortcuts {
        pub fn bind(
            ctx: &egui::Context,
            wanted: Vec<(Action, String)>,
            events: Sender<Action>,
            news: Sender<Result<String>>,
        ) -> Self {
            let stop: Arc<AtomicBool> = Arc::default();
            let (end, ctx) = (stop.clone(), ctx.clone());
            let thread = thread::Builder::new()
                .name("hotkeys".into())
                .spawn(move || {
                    let done = block_on(run(&ctx, &wanted, &events, &news, &end));
                    if let Err(e) = done {
                        let _ = news.send(Err(e));
                        ctx.request_repaint();
                    }
                })
                .expect("spawn hotkey thread");
            Self { stop, thread }
        }
    }

    impl Drop for Shortcuts {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            // Wakes `block_on`, which then sees the flag. The session ends on that thread.
            self.thread.thread().unpark();
        }
    }

    async fn run(
        ctx: &egui::Context,
        wanted: &[(Action, String)],
        events: &Sender<Action>,
        news: &Sender<Result<String>>,
        stop: &AtomicBool,
    ) -> Result<()> {
        let missing = |_| anyhow!("This desktop does not offer hotkeys to apps");
        let portal = GlobalShortcuts::new().await.map_err(missing)?;
        let session = portal.create_session(Default::default()).await.map_err(missing)?;
        let mut pressed = pin!(portal.receive_activated().await.map_err(missing)?);
        let shortcut = |(action, trigger): &(Action, String)| {
            let (id, name) = describe(*action);
            NewShortcut::new(id, name).preferred_trigger(trigger.as_str())
        };
        let keys: Vec<NewShortcut> = wanted.iter().map(shortcut).collect();
        // May show a system dialog, so it can take as long as the user likes.
        let bound = async {
            let request = portal.bind_shortcuts(&session, &keys, None, Default::default()).await?;
            request.response()
        }
        .await;
        if stop.load(Ordering::Acquire) {
            let _ = session.close().await;
            return Ok(());
        }
        match bound {
            Ok(b) if !b.shortcuts().is_empty() => {
                let shown: Vec<&str> = b.shortcuts().iter().map(|s| s.trigger_description()).collect();
                let _ = news.send(Ok(shown.join(", ")));
                ctx.request_repaint();
            }
            _ => {
                let _ = session.close().await;
                bail!("The desktop did not allow the hotkeys");
            }
        }
        loop {
            let next = std::future::poll_fn(|cx| {
                if stop.load(Ordering::Acquire) {
                    return Poll::Ready(None);
                }
                pressed.as_mut().poll_next(cx)
            })
            .await;
            let Some(event) = next else { break };
            let action = wanted.iter().find(|(a, _)| describe(*a).0 == event.shortcut_id());
            let Some((action, _)) = action else { continue };
            let _ = events.send(*action);
            ctx.request_repaint();
        }
        let _ = session.close().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL_ALT: Modifiers = Modifiers { alt: true, ctrl: true, shift: false, mac_cmd: false, command: true };

    #[test]
    fn combos_roundtrip_through_the_settings_file() {
        for s in ["Ctrl+Alt+R", "Ctrl+Alt+Shift+9", "F9", "Shift+F12", "Alt+Z@Y"] {
            assert_eq!(Combo::parse(s).unwrap().key(), s);
        }
        assert_eq!(Combo::default_record().key(), "Ctrl+Alt+R");
        for s in ["", "Ctrl+", "Hyper+R", "Ctrl+Nope", "R", "Shift+R"] {
            assert_eq!(Combo::parse(s), None, "{s}");
        }
    }

    #[test]
    fn keys_needed_for_typing_are_refused() {
        assert!(Combo::from_press(Key::A, None, Modifiers::NONE).is_none());
        assert!(Combo::from_press(Key::A, None, Modifiers::SHIFT).is_none());
        assert!(Combo::from_press(Key::Escape, None, CTRL_ALT).is_none());
        assert!(Combo::from_press(Key::F5, None, Modifiers::NONE).is_some());
        assert!(Combo::from_press(Key::A, None, CTRL_ALT).is_some());
    }

    #[test]
    fn every_offered_key_can_be_registered() {
        let usable: Vec<&Key> = Key::ALL.iter().filter(|k| code(**k).is_some()).collect();
        assert!(usable.len() >= 26 + 10 + 24, "{usable:?}");
        let hot = Combo::parse("Ctrl+Alt+R").unwrap().hotkey().unwrap();
        assert_eq!((hot.key, hot.mods), (Code::KeyR, Mods::CONTROL | Mods::ALT));
    }

    #[test]
    fn the_same_keys_twice_are_refused() {
        let c = Combo::default_record();
        let twice = [(Action::Record, c.clone()), (Action::Pause, Combo::default_pause()), (Action::Shot, c)];
        assert!(Hotkeys::register(&egui::Context::default(), &twice).is_err());
        assert!(TARGET.lock().unwrap().is_none());
    }

    /// Needs an X server that takes synthetic keys: `xvfb-run cargo test -- --ignored x11`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an X server"]
    fn x11_reports_the_keys_and_gives_them_back() {
        use std::time::Duration;
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
        use x11rb::protocol::xtest::ConnectionExt as _;
        use x11rb::wrapper::ConnectionExt as _;
        let (record, pause) = (Combo::default_record(), Combo::default_pause());
        let wanted = [(Action::Record, record.clone()), (Action::Pause, pause)];
        let ctx = egui::Context::default();
        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        let min = conn.setup().min_keycode;
        let map = conn.get_keyboard_mapping(min, conn.setup().max_keycode - min + 1).unwrap().reply().unwrap();
        let find = |sym: u32| {
            let i = map.keysyms.iter().position(|k| *k == sym).unwrap();
            min + (i / usize::from(map.keysyms_per_keycode)) as u8
        };
        let codes = [find(0xffe3), find(0xffe9), find(0x72)]; // Control_L, Alt_L, r
        let press = || {
            for (kind, keys) in [(KEY_PRESS_EVENT, codes), (KEY_RELEASE_EVENT, codes)] {
                for k in keys {
                    conn.xtest_fake_input(kind, k, 0, root, 0, 0, 0).unwrap();
                }
            }
            conn.sync().unwrap();
        };
        let hot = Hotkeys::register(&ctx, &wanted).unwrap();
        press();
        assert_eq!(hot.events.recv_timeout(Duration::from_secs(2)), Ok(Action::Record));

        // Someone else asking for the same keys is told so.
        let other = GlobalHotKeyManager::new().unwrap();
        assert!(other.register(record.hotkey().unwrap()).is_err());
        drop(hot);
        std::thread::sleep(Duration::from_millis(200));
        other.register(record.hotkey().unwrap()).expect("free again");
        let taken = Hotkeys::register(&ctx, &wanted).err().unwrap().to_string();
        assert!(taken.contains("already taken"), "{taken}");
    }
}
