//! One-key push-to-talk through an X11 key grab, so the key never reaches other apps.
//!
//! Hold the key to record and let go to paste. Tap it (or press Space while holding) to lock:
//! recording goes on hands-free until the next press. Esc cancels. One key rather than
//! Windows' Ctrl+Win, so it can sit on a single button such as a Steam Deck back grip.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;

use crate::win;
use crate::x::{Error, X, XK_ESCAPE, XK_SPACE};

pub const DEFAULT: &str = "F9";
/// Let go sooner than this (ms) and it was a tap, which locks.
const TAP_MS: u32 = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Start,
    Lock,
    Stop,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Talk,
    Space,
    Escape,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    /// Since when (X server time, ms).
    Hold(u32),
    Locked,
}

struct Combo {
    state: State,
    /// The talk key is physically down (its auto-repeat must not count as new presses).
    down: bool,
}

impl Combo {
    /// `now` is when the key moved, not when we got to it: opening the mic can hold us up, and a
    /// quick tap must still count as one.
    fn handle(&mut self, key: Key, down: bool, now: u32) -> Option<Action> {
        let repeat = key == Key::Talk && down && self.down;
        if key == Key::Talk {
            self.down = down;
        }
        let (state, action) = match (self.state, key, down) {
            _ if repeat => return None,
            (State::Idle, Key::Talk, true) => (State::Hold(now), Action::Start),
            (State::Hold(t), Key::Talk, false) if now.wrapping_sub(t) < TAP_MS => (State::Locked, Action::Lock),
            (State::Hold(_), Key::Talk, false) => (State::Idle, Action::Stop),
            (State::Hold(_), Key::Space, true) => (State::Locked, Action::Lock),
            (State::Locked, Key::Talk, true) => (State::Idle, Action::Stop),
            (State::Hold(_) | State::Locked, Key::Escape, true) => (State::Idle, Action::Cancel),
            _ => return None,
        };
        self.state = state;
        Some(action)
    }
}

/// The configured key: `hotkey.txt` in the data dir, e.g. "F9" or "Ctrl+Alt+D".
pub fn configured() -> String {
    let text = std::fs::read_to_string(win::data_dir().join("hotkey.txt")).unwrap_or_default();
    let spec = text.trim();
    if spec.is_empty() {
        return DEFAULT.into();
    }
    if parse(spec).is_none() {
        win::log(&format!("hotkey.txt: can't read {spec:?}, using {DEFAULT}"));
        return DEFAULT.into();
    }
    spec.into()
}

fn parse(spec: &str) -> Option<(u16, u32)> {
    let mut parts: Vec<String> = spec.split('+').map(|p| p.trim().to_lowercase()).collect();
    let key = parts.pop()?;
    let mut mods = 0u16;
    for m in parts {
        mods |= u16::from(match m.as_str() {
            "ctrl" | "control" => ModMask::CONTROL,
            "alt" => ModMask::M1,
            "shift" => ModMask::SHIFT,
            "super" | "win" | "meta" => ModMask::M4,
            _ => return None,
        });
    }
    let sym = match key.as_str() {
        "space" => XK_SPACE,
        "pause" => 0xFF13,
        "scrolllock" => 0xFF14,
        "insert" => 0xFF63,
        "menu" => 0xFF67,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.as_bytes()[0] as u32,
        k => match k.strip_prefix('f')?.parse::<u32>() {
            Ok(n @ 1..=24) => 0xFFBE + n - 1,
            _ => return None,
        },
    };
    Some((mods, sym))
}

pub struct Hotkey {
    x: Arc<X>,
    combo: Combo,
    mods: u16,
    pub key: Keycode,
    space: Keycode,
    escape: Keycode,
    grabbed: bool,
}

impl Hotkey {
    pub fn new(x: Arc<X>, spec: &str) -> Result<Self, Error> {
        let (mods, sym) = parse(spec).ok_or("unknown hotkey")?;
        let code = |sym, name: &str| x.keycode(sym).ok_or_else(|| format!("the keyboard layout has no {name} key"));
        let (key, space, escape) = (code(sym, spec)?, code(XK_SPACE, "Space")?, code(XK_ESCAPE, "Esc")?);
        // Holding a key otherwise looks like a stream of releases and presses.
        x.conn.xkb_use_extension(1, 0)?.reply()?;
        let detectable = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let none = xkb::BoolCtrl::default();
        x.conn.xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), detectable, detectable, none, none, none)?.reply()?;
        Ok(Self { x, combo: Combo { state: State::Idle, down: false }, mods, key, space, escape, grabbed: false })
    }

    /// Back to idle (e.g. recording stopped by itself).
    pub fn reset(&mut self) {
        self.combo.state = State::Idle;
        self.grab_escape(false);
    }

    /// Takes the key, or gives it back while paused. Fails if another app already has it.
    pub fn set_enabled(&mut self, on: bool) -> Result<(), Error> {
        if on == self.grabbed {
            return Ok(());
        }
        self.reset();
        for m in lock_variants(self.mods) {
            if on {
                if let Err(e) = self.x.conn.grab_key(false, self.x.root, m, self.key, GrabMode::ASYNC, GrabMode::ASYNC)?.check() {
                    self.x.conn.ungrab_key(self.key, self.x.root, ModMask::ANY)?;
                    self.x.conn.flush()?;
                    return Err(format!("another app is using this key ({e})").into());
                }
            } else {
                self.x.conn.ungrab_key(self.key, self.x.root, m)?;
            }
        }
        self.x.conn.flush()?;
        self.grabbed = on;
        Ok(())
    }

    /// Esc is only taken from other apps while a hands-free recording runs.
    fn grab_escape(&self, on: bool) {
        for m in lock_variants(0) {
            let _ = if on {
                self.x.conn.grab_key(false, self.x.root, m, self.escape, GrabMode::ASYNC, GrabMode::ASYNC).map(|c| c.ignore_error())
            } else {
                self.x.conn.ungrab_key(self.escape, self.x.root, m).map(|c| c.ignore_error())
            };
        }
        let _ = self.x.conn.flush();
    }

    pub fn on_key(&mut self, code: Keycode, down: bool, time: u32) -> Option<Action> {
        let key = match code {
            c if c == self.key => Key::Talk,
            c if c == self.space => Key::Space,
            c if c == self.escape => Key::Escape,
            _ => return None,
        };
        let action = self.combo.handle(key, down, time);
        match action {
            Some(Action::Lock) => self.grab_escape(true),
            Some(Action::Stop | Action::Cancel) => self.grab_escape(false),
            _ => {}
        }
        action
    }
}

/// `mods` with every combination of Caps Lock and Num Lock, which grabs otherwise treat as different.
fn lock_variants(mods: u16) -> [ModMask; 4] {
    let (caps, num) = (u16::from(ModMask::LOCK), u16::from(ModMask::M2));
    [mods, mods | caps, mods | num, mods | caps | num].map(ModMask::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    /// (milliseconds, key, down) -> actions
    fn run(seq: &[(u32, Key, bool)]) -> Vec<Action> {
        let mut c = Combo { state: State::Idle, down: false };
        seq.iter().filter_map(|&(ms, k, d)| c.handle(k, d, u32::MAX.wrapping_add(ms))).collect()
    }
    const T: Key = Key::Talk;

    #[test]
    fn hold_ignores_repeat_and_stops_on_release() {
        assert_eq!(run(&[(0, T, true), (400, T, true), (430, T, true), (900, T, false)]), [Start, Stop]);
    }

    #[test]
    fn tap_locks_and_next_press_stops_once() {
        let tap_tap = [(0, T, true), (100, T, false), (5000, T, true), (5100, T, false)];
        assert_eq!(run(&tap_tap), [Start, Lock, Stop]);
        let mut again = tap_tap.to_vec();
        again.extend([(6000, T, true), (7000, T, false)]);
        assert_eq!(run(&again), [Start, Lock, Stop, Start, Stop]);
    }

    #[test]
    fn space_locks_and_esc_cancels() {
        assert_eq!(run(&[(0, T, true), (500, Key::Space, true), (900, T, false), (2000, Key::Escape, true)]), [Start, Lock, Cancel]);
        assert_eq!(run(&[(0, T, true), (500, Key::Escape, true), (900, T, false)]), [Start, Cancel]);
        assert_eq!(run(&[(0, Key::Escape, true), (10, Key::Space, true)]), []);
    }

    #[test]
    fn specs() {
        assert_eq!(parse("F9"), Some((0, 0xFFC6)));
        assert_eq!(parse("ctrl + Alt+D"), Some((u16::from(ModMask::CONTROL | ModMask::M1), 'd' as u32)));
        assert_eq!(parse("F99"), None);
        assert_eq!(parse("hyper+x"), None);
        assert_eq!(parse(""), None);
    }
}
