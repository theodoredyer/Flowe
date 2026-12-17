//! X11 plumbing shared by the overlay, dashboard and hotkey: the connection, image upload, the
//! clipboard (we own the selection and answer requests for it) and the synthetic paste.

use std::sync::Arc;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        UTF8_STRING,
        CLIPBOARD,
        TARGETS,
        TEXT,
        TEXT_PLAIN: b"text/plain",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        _NET_ACTIVE_WINDOW,
        _NET_WM_ICON,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WORKAREA,
    }
}

pub const XK_SHIFT_L: u32 = 0xFFE1;
pub const XK_INSERT: u32 = 0xFF63;
pub const XK_ESCAPE: u32 = 0xFF1B;
pub const XK_SPACE: u32 = 0x20;
/// Shift_L ..= Hyper_R: every modifier keysym.
const XK_MODIFIERS: std::ops::RangeInclusive<u32> = 0xFFE1..=0xFFEE;
const XK_LOCKS: [u32; 2] = [0xFFE5, 0xFFE6]; // Caps Lock, Shift Lock: being "down" doesn't matter

pub struct X {
    pub conn: RustConnection,
    pub root: Window,
    pub root_visual: Visualid,
    pub root_depth: u8,
    pub atoms: Atoms,
    /// Display scale: 1.0 at 96 dpi.
    pub scale: f32,
    screen: usize,
}

impl X {
    pub fn connect() -> Result<Arc<Self>, Error> {
        let (conn, screen) = x11rb::connect(None)?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let s = &conn.setup().roots[screen];
        let (root, root_visual, root_depth) = (s.root, s.root_visual, s.root_depth);
        let scale = x11rb::resource_manager::new_from_default(&conn)
            .ok()
            .and_then(|db| db.get_value::<f32>("Xft.dpi", "Xft.Dpi").ok().flatten())
            .map_or(1.0, |dpi| (dpi / 96.0).clamp(0.5, 4.0));
        // Panel moves show up as _NET_WORKAREA changes, monitor changes through RandR.
        let root_events = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.change_window_attributes(root, &root_events)?;
        conn.randr_select_input(root, x11rb::protocol::randr::NotifyMask::SCREEN_CHANGE)?;
        conn.flush()?;
        Ok(Arc::new(Self { conn, root, root_visual, root_depth, atoms, scale, screen }))
    }

    /// A 32-bit (alpha) visual, for the see-through overlay.
    pub fn argb_visual(&self) -> Option<Visualid> {
        let s = &self.conn.setup().roots[self.screen];
        s.allowed_depths.iter().find(|d| d.depth == 32)?.visuals.iter().find(|v| v.class == VisualClass::TRUE_COLOR).map(|v| v.visual_id)
    }

    /// The primary monitor minus panels: (left, top, right, bottom).
    pub fn work_area(&self) -> (i32, i32, i32, i32) {
        let s = &self.conn.setup().roots[self.screen];
        let mut r = (0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32);
        let monitors = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()).map(|m| m.monitors).unwrap_or_default();
        if let Some(m) = monitors.iter().find(|m| m.primary).or(monitors.first()) {
            r = (m.x as i32, m.y as i32, m.x as i32 + m.width as i32, m.y as i32 + m.height as i32);
        }
        let wa = self.conn.get_property(false, self.root, self.atoms._NET_WORKAREA, AtomEnum::CARDINAL, 0, 4).ok().and_then(|c| c.reply().ok());
        if let Some(wa) = wa.and_then(|p| p.value32().map(|v| v.map(|v| v as i32).collect::<Vec<_>>()))
            && wa.len() == 4
        {
            let i = (r.0.max(wa[0]), r.1.max(wa[1]), r.2.min(wa[0] + wa[2]), r.3.min(wa[1] + wa[3]));
            if i.2 > i.0 && i.3 > i.1 {
                return i;
            }
        }
        r
    }

    /// Uploads a whole window's pixels (BGRA rows, top-down), in strips the server accepts.
    pub fn put_image(&self, win: Window, gc: Gcontext, depth: u8, w: u16, h: u16, bgra: &[u8]) -> Result<(), Error> {
        let stride = w as usize * 4;
        if stride == 0 {
            return Ok(());
        }
        let rows = ((self.conn.maximum_request_bytes().min(1 << 20) - 64) / stride).max(1);
        for (i, strip) in bgra[..stride * h as usize].chunks(rows * stride).enumerate() {
            let height = (strip.len() / stride) as u16;
            self.conn.put_image(ImageFormat::Z_PIXMAP, win, gc, w, height, 0, (i * rows) as i16, 0, depth, strip)?;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// The keycode that produces `keysym`, preferring one that does so unshifted.
    pub fn keycode(&self, keysym: u32) -> Option<Keycode> {
        let (per, map) = self.keymap()?;
        (0..per).find_map(|col| map.chunks(per).position(|syms| syms.get(col) == Some(&keysym))).map(|i| self.conn.setup().min_keycode + i as u8)
    }

    fn keymap(&self) -> Option<(usize, Vec<u32>)> {
        let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
        let r = self.conn.get_keyboard_mapping(min, max - min + 1).ok()?.reply().ok()?;
        (r.keysyms_per_keycode > 0).then_some((r.keysyms_per_keycode as usize, r.keysyms))
    }

    /// Whether `key` or any modifier is held: pasting now would fire some other shortcut.
    pub fn keys_held(&self, key: Keycode) -> bool {
        let Some(down) = self.conn.query_keymap().ok().and_then(|c| c.reply().ok()) else { return false };
        let is_down = |k: u8| down.keys[k as usize / 8] & (1 << (k % 8)) != 0;
        if is_down(key) {
            return true;
        }
        let Some((per, map)) = self.keymap() else { return false };
        let min = self.conn.setup().min_keycode;
        map.chunks(per).enumerate().any(|(i, syms)| XK_MODIFIERS.contains(&syms[0]) && !XK_LOCKS.contains(&syms[0]) && is_down(min + i as u8))
    }

    /// Shift+Insert: pastes in terminals as well as in ordinary apps, unlike Ctrl+V.
    pub fn send_paste(&self) -> Result<(), Error> {
        let shift = self.keycode(XK_SHIFT_L).ok_or("no Shift key")?;
        let insert = self.keycode(XK_INSERT).ok_or("no Insert key")?;
        for (kind, key) in [(KEY_PRESS_EVENT, shift), (KEY_PRESS_EVENT, insert), (KEY_RELEASE_EVENT, insert), (KEY_RELEASE_EVENT, shift)] {
            self.conn.xtest_fake_input(kind, key, CURRENT_TIME, self.root, 0, 0, 0)?;
        }
        self.conn.flush()?;
        Ok(())
    }
}

/// Text we offer as the clipboard and as the primary selection (Shift+Insert reads the latter in
/// terminals). X has no central clipboard, so requests are answered for as long as we own it.
pub struct Clipboard {
    x: Arc<X>,
    owner: Window,
    text: String,
}

impl Clipboard {
    pub fn new(x: Arc<X>) -> Result<Self, Error> {
        let owner = x.conn.generate_id()?;
        x.conn.create_window(COPY_DEPTH_FROM_PARENT, owner, x.root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())?;
        Ok(Self { x, owner, text: String::new() })
    }

    pub fn set(&mut self, text: String) -> Result<(), Error> {
        self.text = text;
        for sel in [self.x.atoms.CLIPBOARD, AtomEnum::PRIMARY.into()] {
            self.x.conn.set_selection_owner(self.owner, sel, CURRENT_TIME)?;
        }
        self.x.conn.flush()?;
        let got = self.x.conn.get_selection_owner(self.x.atoms.CLIPBOARD)?.reply()?.owner;
        if got == self.owner { Ok(()) } else { Err("another app kept the clipboard".into()) }
    }

    pub fn serve(&self, ev: &SelectionRequestEvent) -> Result<(), Error> {
        let (a, conn) = (&self.x.atoms, &self.x.conn);
        let text_types = [a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.TEXT_PLAIN, a.TEXT, AtomEnum::STRING.into()];
        // Pre-ICCCM clients leave the property empty and mean the target.
        let prop = if ev.property == x11rb::NONE { ev.target } else { ev.property };
        let answered = if ev.target == a.TARGETS {
            let list: Vec<u32> = std::iter::once(a.TARGETS).chain(text_types).collect();
            conn.change_property32(PropMode::REPLACE, ev.requestor, prop, AtomEnum::ATOM, &list)?;
            true
        } else if text_types.contains(&ev.target) && self.text.len() < conn.maximum_request_bytes() - 64 {
            let ty = if ev.target == a.TEXT { a.UTF8_STRING } else { ev.target };
            conn.change_property8(PropMode::REPLACE, ev.requestor, prop, ty, self.text.as_bytes())?;
            true
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: ev.time,
            requestor: ev.requestor,
            selection: ev.selection,
            target: ev.target,
            property: if answered { prop } else { x11rb::NONE },
        };
        conn.send_event(false, ev.requestor, EventMask::NO_EVENT, notify)?;
        conn.flush()?;
        Ok(())
    }
}
