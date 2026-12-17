//! The dashboard window on X11, fully owner-drawn (dark): status, stat cards, preferences and
//! recording history. Follows the layout of the Windows ui.rs. Closing it only hides it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use crate::draw::{capsule, circle, fill, rect, rounded_rect};
use crate::history::{Entry, History, fmt_duration};
use crate::icon;
use crate::loader::Loader;
use crate::settings::Settings;
use crate::sound::Pack;
use crate::text::{self, Align, Face};
use crate::tray::Status;
use crate::viz::Style;
use crate::x::{Error, X};

const MAX_ROWS: usize = 1000;
const DOUBLE_CLICK_MS: u32 = 400;
const CONFIRM: Duration = Duration::from_secs(3);

// Surfaces.
const BG: [u8; 4] = [20, 20, 22, 255];
const CARD: [u8; 4] = [28, 28, 32, 255];
const BORDER: [u8; 4] = [42, 42, 48, 255];
const DIVIDER: [u8; 4] = [34, 34, 39, 255];
const ROW_HOVER: [u8; 4] = [38, 38, 44, 255];
const ROW_SELECTED: [u8; 4] = [48, 48, 56, 255];
const BTN: [u8; 4] = [44, 44, 51, 255];
const BTN_HOVER: [u8; 4] = [58, 58, 66, 255];
const THUMB: [u8; 4] = [74, 74, 84, 255];
const SELECTED: [u8; 4] = [236, 236, 240, 255];
const GREEN: [u8; 4] = [34, 197, 94, 255];
const RED: [u8; 4] = [239, 68, 68, 255];
const AMBER: [u8; 4] = [245, 158, 11, 255];
const GREY: [u8; 4] = [113, 113, 122, 255];
// Text.
const T_WHITE: [u8; 4] = [237, 237, 240, 255];
const T_GREY: [u8; 4] = [139, 139, 147, 255];
const T_DIM: [u8; 4] = [98, 98, 106, 255];
const T_GREEN: [u8; 4] = [34, 197, 94, 255];
const T_INK: [u8; 4] = [20, 20, 24, 255]; // dark text on the selected segment

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Pause,
    Clear,
    Row(usize),
    Thumb,
    Style(usize),
    Loader(usize),
    Sound(usize),
    Sounds,
}

pub enum UiEvent {
    TogglePause,
    ClearHistory,
    Copy(String),
    SetStyle(Style),
    SetLoader(Loader),
    SetSound(Pack),
    ToggleSounds,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct R {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl R {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    fn inset(&self, d: i32) -> R {
        R { x: self.x + d, y: self.y + d, w: self.w - 2 * d, h: self.h - 2 * d }
    }
}

struct Layout {
    dot: (f32, f32),
    status: R,
    pause: R,
    cards: [R; 4],
    today: R,
    labels: [R; 3],
    styles: [R; 4],
    loaders: [R; 4],
    packs: [R; 4],
    sounds: R,
    hist: R,
    title: R,
    notice: R,
    clear: R,
    cols_hdr: R,
    list: R,
    row_h: i32,
    col_x: [i32; 4],
    col_w: [i32; 4],
    max_scroll: i32,
    thumb: Option<R>,
}

pub struct Ui {
    x: Arc<X>,
    pub win: Window,
    gc: Gcontext,
    cursors: [Cursor; 2], // arrow, hand
    s: f32,
    w: i32,
    h: i32,
    mapped: bool,
    dirty: bool,
    /// How to talk, for the empty history ("Hold F9 ...").
    hotkey: String,
    status: Status,
    status_text: String,
    button_label: String,
    stats: [String; 4],
    today: String,
    rows: Vec<Entry>,
    selected: Option<usize>,
    last_click: Option<(Hit, u32)>,
    hover: Hit,
    scroll: i32,
    drag: Option<(i32, i32)>, // (mouse y at grab, scroll at grab)
    notice: Option<String>,
    clear_armed: Option<Instant>,
    prefs: Settings,
}

fn px(s: f32, v: i32) -> i32 {
    (v as f32 * s).round() as i32
}

impl Ui {
    pub fn new(x: Arc<X>, hotkey: &str) -> Result<Self, Error> {
        let (c, s) = (&x.conn, x.scale);
        let (w, h) = (px(s, 760), px(s, 640));
        let (win, gc) = (c.generate_id()?, c.generate_id()?);
        let events = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::POINTER_MOTION
            | EventMask::LEAVE_WINDOW
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::KEY_PRESS;
        let bg = u32::from_be_bytes([0, BG[0], BG[1], BG[2]]); // no white flash before the first paint
        let aux = CreateWindowAux::new().background_pixel(bg).event_mask(events);
        c.create_window(x.root_depth, win, x.root, 0, 0, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, x.root_visual, &aux)?.check()?;
        c.create_gc(gc, win, &CreateGCAux::new())?;
        c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Flowe")?;
        c.change_property8(PropMode::REPLACE, win, x.atoms._NET_WM_NAME, x.atoms.UTF8_STRING, b"Flowe")?;
        c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"flowe\0Flowe\0")?;
        c.change_property32(PropMode::REPLACE, win, x.atoms.WM_PROTOCOLS, AtomEnum::ATOM, &[x.atoms.WM_DELETE_WINDOW])?;
        c.change_property32(PropMode::REPLACE, win, x.atoms._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
        if let Some(badge) = icon::badge(64, icon::INK, 255) {
            let mut data = vec![64u32, 64];
            data.extend(badge.pixels().iter().map(|p| {
                let p = p.demultiply();
                u32::from_be_bytes([p.alpha(), p.red(), p.green(), p.blue()])
            }));
            c.change_property32(PropMode::REPLACE, win, x.atoms._NET_WM_ICON, AtomEnum::CARDINAL, &data)?;
        }
        let hints = WmSizeHints { min_size: Some((px(s, 640), px(s, 560))), ..WmSizeHints::new() };
        hints.set_normal_hints(c, win)?;

        let font = c.generate_id()?;
        c.open_font(font, b"cursor")?;
        let cursor = |glyph: u16| -> Result<Cursor, Error> {
            let id = c.generate_id()?;
            c.create_glyph_cursor(id, font, font, glyph, glyph + 1, 0, 0, 0, 0xFFFF, 0xFFFF, 0xFFFF)?;
            Ok(id)
        };
        let cursors = [cursor(68)?, cursor(60)?]; // XC_left_ptr, XC_hand2
        c.close_font(font)?;
        c.flush()?;
        Ok(Self {
            win,
            gc,
            cursors,
            s,
            w,
            h,
            mapped: false,
            dirty: false,
            hotkey: hotkey.into(),
            status: Status::Loading,
            status_text: String::new(),
            button_label: "Pause".into(),
            stats: ["–", "–", "–", "–"].map(Into::into),
            today: String::new(),
            rows: Vec::new(),
            selected: None,
            last_click: None,
            hover: Hit::None,
            scroll: 0,
            drag: None,
            notice: None,
            clear_armed: None,
            prefs: Settings::default(),
            x,
        })
    }

    // ----- state setters (each schedules a repaint) -----

    pub fn set_status(&mut self, status: Status, text: &str, button: &str) {
        self.status = status;
        self.status_text = text.into();
        self.button_label = button.into();
        self.dirty = true;
    }

    pub fn set_prefs(&mut self, s: &Settings) {
        self.prefs = *s;
        self.dirty = true;
    }

    pub fn set_notice(&mut self, notice: Option<&str>) {
        self.notice = notice.map(Into::into);
        self.dirty = true;
    }

    pub fn set_stats(&mut self, h: &History) {
        let st = h.stats();
        let wpm = if st.audio_ms > 0 { format!("{:.0}", st.wpm()) } else { "–".into() };
        self.stats = [thousands(st.recordings), thousands(st.words), fmt_duration(st.audio_ms), wpm];
        self.today = if st.recordings == 0 {
            String::new()
        } else {
            format!(
                "Today: {} recordings, {} words   ·   transcription takes {:.2}s on average, {:.0}× faster than realtime",
                st.today_recordings,
                thousands(st.today_words),
                st.avg_latency_s(),
                st.speed()
            )
        };
        self.dirty = true;
    }

    /// Refill the list, newest first.
    pub fn rebuild(&mut self, h: &History) {
        self.rows = h.entries.iter().rev().take(MAX_ROWS).cloned().collect();
        self.selected = None;
        self.scroll = 0;
        self.set_stats(h);
    }

    pub fn prepend(&mut self, e: &Entry) {
        self.rows.insert(0, e.clone());
        self.rows.truncate(MAX_ROWS);
        self.selected = self.selected.map(|i| i + 1).filter(|&i| i < self.rows.len());
        self.dirty = true;
    }

    pub fn show(&mut self) {
        let c = &self.x.conn;
        let _ = c.map_window(self.win).map(|c| c.ignore_error());
        // Source 2 ("pager"): the user asked for this window, so let it take the focus.
        let msg = ClientMessageEvent::new(32, self.win, self.x.atoms._NET_ACTIVE_WINDOW, [2, x11rb::CURRENT_TIME, 0, 0, 0]);
        let _ = c.send_event(false, self.x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, msg).map(|c| c.ignore_error());
        let _ = c.flush();
    }

    fn hide(&self) {
        // A withdraw, per ICCCM, so the window manager forgets it even if it was minimized.
        let gone = UnmapNotifyEvent { response_type: UNMAP_NOTIFY_EVENT, sequence: 0, event: self.x.root, window: self.win, from_configure: false };
        let _ = self.x.conn.unmap_window(self.win).map(|c| c.ignore_error());
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = self.x.conn.send_event(false, self.x.root, mask, gone).map(|c| c.ignore_error());
        let _ = self.x.conn.flush();
    }

    /// When `tick` next needs calling: the "confirm clear?" state expires.
    pub fn deadline(&self) -> Option<Instant> {
        self.clear_armed
    }

    pub fn tick(&mut self, now: Instant) {
        if self.clear_armed.is_some_and(|t| now >= t) {
            self.clear_armed = None;
            self.dirty = true;
        }
    }

    // ----- layout -----

    fn clear_label(&self) -> &'static str {
        if self.clear_armed.is_some() { "Click again to clear everything" } else { "Clear history" }
    }

    fn face(&self, bold: bool, pt: f32) -> Face {
        Face { bold, px: pt * 96.0 / 72.0 * self.s }
    }

    fn layout(&self) -> Layout {
        let p = |v: i32| px(self.s, v);
        let (w, h) = (self.w, self.h);
        let m = p(20);
        let pause = R { x: w - m - p(104), y: p(16), w: p(104), h: p(32) };
        let status = R { x: m + p(20), y: p(16), w: (pause.x - m - p(20) - p(12)).max(10), h: p(32) };
        let gap = p(12);
        let cw = (w - 2 * m - 3 * gap) / 4;
        let cards = [0, 1, 2, 3].map(|i| R { x: m + i * (cw + gap), y: p(62), w: cw, h: p(78) });
        let today = R { x: m, y: p(152), w: w - 2 * m, h: p(18) };
        // Preference rows, each a segmented control: indicator style, loader, sound pack (with the
        // sounds on/off switch at the end of its row).
        let rows = [0, 1, 2].map(|i| p(182) + i * p(38));
        let labels = rows.map(|y| R { x: m, y, w: p(70), h: p(30) });
        let [styles, loaders, packs] = rows.map(|y| [0, 1, 2, 3].map(|i| R { x: m + p(74) + i * p(92), y, w: p(86), h: p(30) }));
        let sounds = R { x: w - m - p(40), y: rows[2] + p(5), w: p(40), h: p(20) };
        let hist = R { x: m, y: p(302), w: w - 2 * m, h: (h - p(302) - m).max(p(120)) };
        let title = R { x: hist.x + p(14), y: hist.y + p(10), w: p(70), h: p(22) };
        let clear_w = text::measure(self.face(false, 9.5), self.clear_label()).ceil() as i32 + p(4);
        let clear = R { x: hist.x + hist.w - p(14) - clear_w, y: hist.y + p(10), w: clear_w, h: p(22) };
        let notice = R { x: title.x + title.w, y: title.y, w: (clear.x - title.x - title.w - p(12)).max(10), h: title.h };
        let cols_hdr = R { x: hist.x, y: hist.y + p(42), w: hist.w, h: p(18) };
        let list = R { x: hist.x + 1, y: hist.y + p(62), w: hist.w - 2, h: (hist.h - p(62) - p(6)).max(0) };
        let row_h = p(30).max(1);
        // The time column fits "10-07 15:40".
        let col_x = [hist.x + p(14), hist.x + p(96), hist.x + p(156), hist.x + p(216)];
        let col_w = [p(80), p(52), p(48), (hist.w - p(216) - p(24)).max(10)];
        let content = self.rows.len() as i32 * row_h;
        let max_scroll = (content - list.h).max(0);
        let thumb = (max_scroll > 0).then(|| {
            let th = (list.h * list.h / content.max(1)).max(p(24)).min(list.h);
            let ty = list.y + (list.h - th) * self.scroll.min(max_scroll) / max_scroll;
            R { x: list.x + list.w - p(8), y: ty, w: p(4), h: th }
        });
        let dot = ((m + p(6)) as f32, p(32) as f32);
        Layout {
            dot, status, pause, cards, today, labels, styles, loaders, packs, sounds, hist, title, notice, clear, cols_hdr, list, row_h, col_x,
            col_w, max_scroll, thumb,
        }
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let l = self.layout();
        let in_row = |rs: &[R; 4]| rs.iter().position(|r| r.contains(x, y));
        // The thumb is thin: a wider strip grabs it.
        let grip = |t: R| R { x: t.x - px(self.s, 6), w: t.w + px(self.s, 12), ..t };
        if l.pause.contains(x, y) {
            Hit::Pause
        } else if l.clear.contains(x, y) {
            Hit::Clear
        } else if let Some(i) = in_row(&l.styles) {
            Hit::Style(i)
        } else if let Some(i) = in_row(&l.loaders) {
            Hit::Loader(i)
        } else if let Some(i) = in_row(&l.packs) {
            Hit::Sound(i)
        } else if l.sounds.contains(x, y) {
            Hit::Sounds
        } else if l.thumb.is_some_and(|t| grip(t).contains(x, y)) {
            Hit::Thumb
        } else if l.list.contains(x, y) {
            let i = ((y - l.list.y + self.scroll) / l.row_h) as usize;
            if i < self.rows.len() { Hit::Row(i) } else { Hit::None }
        } else {
            Hit::None
        }
    }

    fn set_scroll(&mut self, v: i32) {
        let v = v.clamp(0, self.layout().max_scroll);
        if v != self.scroll {
            self.scroll = v;
            self.dirty = true;
        }
    }

    fn set_hover(&mut self, h: Hit) {
        if h == self.hover {
            return;
        }
        let hand = |h: Hit| !matches!(h, Hit::None | Hit::Thumb);
        if hand(h) != hand(self.hover) {
            let aux = ChangeWindowAttributesAux::new().cursor(self.cursors[hand(h) as usize]);
            let _ = self.x.conn.change_window_attributes(self.win, &aux).map(|c| c.ignore_error());
        }
        self.hover = h;
        self.dirty = true;
    }

    // ----- input -----

    pub fn on_event(&mut self, ev: &Event) -> Option<UiEvent> {
        match ev {
            Event::Expose(e) if e.count == 0 => self.dirty = true,
            Event::MapNotify(_) => (self.mapped, self.dirty) = (true, true),
            Event::UnmapNotify(_) => self.mapped = false,
            Event::ConfigureNotify(e) if (e.width as i32, e.height as i32) != (self.w, self.h) => {
                (self.w, self.h) = (e.width as i32, e.height as i32);
                self.set_scroll(self.scroll);
                self.dirty = true;
            }
            Event::ClientMessage(e) if e.data.as_data32()[0] == self.x.atoms.WM_DELETE_WINDOW => self.hide(),
            Event::KeyPress(e) if Some(e.detail) == self.x.keycode(crate::x::XK_ESCAPE) => self.hide(),
            Event::LeaveNotify(_) if self.drag.is_none() => self.set_hover(Hit::None),
            Event::MotionNotify(e) => {
                let (x, y) = (e.event_x as i32, e.event_y as i32);
                if let Some((y0, s0)) = self.drag {
                    let l = self.layout();
                    if let Some(t) = l.thumb {
                        self.set_scroll(s0 + (y - y0) * l.max_scroll / (l.list.h - t.h).max(1));
                    }
                } else {
                    self.set_hover(self.hit(x, y));
                }
            }
            Event::ButtonRelease(e) if e.detail == 1 => self.drag = None,
            Event::ButtonPress(e) if matches!(e.detail, 4 | 5) => {
                let step = 3 * self.layout().row_h;
                self.set_scroll(self.scroll + if e.detail == 5 { step } else { -step });
            }
            Event::ButtonPress(e) if e.detail == 1 => return self.on_click(e.event_x as i32, e.event_y as i32, e.time),
            _ => {}
        }
        None
    }

    fn on_click(&mut self, x: i32, y: i32, time: u32) -> Option<UiEvent> {
        let hit = self.hit(x, y);
        let double = self.last_click.is_some_and(|(h, t)| h == hit && time.wrapping_sub(t) < DOUBLE_CLICK_MS);
        self.last_click = (!double).then_some((hit, time));
        match hit {
            Hit::Pause => return Some(UiEvent::TogglePause),
            Hit::Style(i) => return Some(UiEvent::SetStyle(Style::ALL[i])),
            Hit::Loader(i) => return Some(UiEvent::SetLoader(Loader::ALL[i])),
            Hit::Sound(i) => return Some(UiEvent::SetSound(Pack::ALL[i])),
            Hit::Sounds => return Some(UiEvent::ToggleSounds),
            Hit::Clear => {
                self.dirty = true;
                if self.clear_armed.take().is_some() {
                    return Some(UiEvent::ClearHistory);
                }
                self.clear_armed = Some(Instant::now() + CONFIRM);
            }
            Hit::Row(i) => {
                self.selected = Some(i);
                self.dirty = true;
                if double {
                    return self.rows.get(i).map(|e| UiEvent::Copy(e.text.clone()));
                }
            }
            Hit::Thumb => self.drag = Some((y, self.scroll)),
            Hit::None => {}
        }
        None
    }

    // ----- painting -----

    /// Repaints if anything changed since last time.
    pub fn paint(&mut self) {
        if !self.dirty || !self.mapped || self.w <= 0 || self.h <= 0 {
            return;
        }
        self.dirty = false;
        let Some(mut pxm) = Pixmap::new(self.w as u32, self.h as u32) else { return };
        self.render(&mut pxm);
        let bgra: Vec<u8> = pxm.data().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        let _ = self.x.put_image(self.win, self.gc, self.x.root_depth, self.w as u16, self.h as u16, &bgra);
    }

    fn render(&self, pxm: &mut Pixmap) {
        let l = self.layout();
        let p = |v: i32| px(self.s, v) as f32;
        let (body, small) = (self.face(false, 9.5), self.face(false, 8.0));

        pxm.fill(tiny_skia::Color::from_rgba8(BG[0], BG[1], BG[2], 255));
        let dot = match self.status {
            Status::Ready => GREEN,
            Status::Recording | Status::Error => RED,
            Status::Paused => AMBER,
            Status::Loading => GREY,
        };
        fill(pxm, circle(l.dot.0, l.dot.1, p(5)), dot);
        text::draw(pxm, self.face(true, 11.0), T_WHITE, &self.status_text, l.status, Align::Left, None);
        pill(pxm, l.pause, if self.hover == Hit::Pause { BTN_HOVER } else { BTN });
        text::draw(pxm, body, T_WHITE, &self.button_label, l.pause, Align::Center, None);

        for (i, (c, label)) in l.cards.iter().zip(["recordings", "words dictated", "of speech", "words / min"]).enumerate() {
            card(pxm, *c, p(10));
            let inner = c.inset(px(self.s, 14));
            text::draw(pxm, self.face(true, 20.0), T_WHITE, &self.stats[i], R { h: px(self.s, 32), ..inner }, Align::Left, None);
            text::draw(pxm, small, T_GREY, label, R { y: inner.y + px(self.s, 37), h: px(self.s, 16), ..inner }, Align::Left, None);
        }
        text::draw(pxm, body, T_GREY, &self.today, l.today, Align::Left, None);

        // Preference rows: (button, label, chosen, hovered).
        let segment = |pxm: &mut Pixmap, r: R, label: &str, chosen: bool, hover: bool| {
            pill(pxm, r, if chosen { SELECTED } else if hover { BTN_HOVER } else { BTN });
            text::draw(pxm, body, if chosen { T_INK } else { T_WHITE }, label, r, Align::Center, None);
        };
        for (r, label) in l.labels.iter().zip(["Indicator", "Loading", "Sounds"]) {
            text::draw(pxm, body, T_GREY, label, *r, Align::Left, None);
        }
        for i in 0..4 {
            segment(pxm, l.styles[i], Style::ALL[i].label(), Style::ALL[i] == self.prefs.style, self.hover == Hit::Style(i));
            segment(pxm, l.loaders[i], Loader::ALL[i].label(), Loader::ALL[i] == self.prefs.loader, self.hover == Hit::Loader(i));
            // With sounds off the chosen pack is still marked, just not lit.
            let chosen = Pack::ALL[i] == self.prefs.sound;
            segment(pxm, l.packs[i], Pack::ALL[i].label(), chosen && self.prefs.sounds, chosen || self.hover == Hit::Sound(i));
        }
        let (on, r) = (self.prefs.sounds, l.sounds);
        pill(pxm, r, if on { GREEN } else if self.hover == Hit::Sounds { BTN_HOVER } else { BTN });
        let (sx, sy, sw, sh) = rf(r);
        fill(pxm, circle(if on { sx + sw - sh / 2.0 } else { sx + sh / 2.0 }, sy + sh / 2.0, sh / 2.0 - p(3)), [250, 250, 250, 255]);

        // History.
        card(pxm, l.hist, p(10));
        text::draw(pxm, self.face(true, 10.5), T_WHITE, "History", l.title, Align::Left, None);
        match &self.notice {
            Some(n) => text::draw(pxm, body, T_GREEN, n, l.notice, Align::Left, None),
            None => text::draw(pxm, body, T_DIM, "double-click a row to copy it again", l.notice, Align::Left, None),
        }
        let clear_color = match (self.clear_armed, self.hover) {
            (Some(_), _) => AMBER,
            (None, Hit::Clear) => T_WHITE,
            _ => T_GREY,
        };
        text::draw(pxm, body, clear_color, self.clear_label(), l.clear, Align::Right, None);
        let aligns = [Align::Left, Align::Right, Align::Right, Align::Left];
        for (i, h) in ["TIME", "LENGTH", "WORDS", "TEXT"].iter().enumerate() {
            let r = R { x: l.col_x[i], y: l.cols_hdr.y, w: l.col_w[i], h: l.cols_hdr.h };
            text::draw(pxm, small, T_DIM, h, r, aligns[i], None);
        }
        if self.rows.is_empty() {
            let hint = format!("No recordings yet. Hold {} and say something.", self.hotkey);
            text::draw(pxm, body, T_GREY, &hint, l.list, Align::Center, None);
        }
        let (lx, _, lw, _) = rf(l.list);
        let end = l.list.y + l.list.h;
        for (i, e) in self.rows.iter().enumerate().skip((self.scroll / l.row_h) as usize) {
            let y = l.list.y + i as i32 * l.row_h - self.scroll;
            if y >= end {
                break;
            }
            let bg = if self.selected == Some(i) {
                Some(ROW_SELECTED)
            } else if self.hover == Hit::Row(i) {
                Some(ROW_HOVER)
            } else {
                None
            };
            // Clamp to the viewport so partially visible rows don't spill out of the card.
            let (top, bottom) = (y.max(l.list.y), (y + l.row_h).min(end));
            if let Some(bg) = bg
                && bottom > top
            {
                fill(pxm, rounded_rect(lx + p(6), top as f32, lw - p(22), (bottom - top) as f32, p(6)), bg);
            }
            let div = y + l.row_h - 1;
            if div >= l.list.y && div < end && i + 1 < self.rows.len() {
                fill(pxm, rect(lx + p(14), div as f32, lw - p(38), 1.0), DIVIDER);
            }
            let cells = [fmt_when(&e.when), fmt_duration(e.audio_ms as u64), e.words.to_string(), e.text.clone()];
            for (c, s) in cells.iter().enumerate() {
                let r = R { x: l.col_x[c], y, w: l.col_w[c], h: l.row_h };
                text::draw(pxm, body, if c == 3 { T_WHITE } else { T_GREY }, s, r, aligns[c], Some(l.list));
            }
        }
        if let Some(t) = l.thumb {
            pill(pxm, t, THUMB);
        }
    }
}

fn rf(r: R) -> (f32, f32, f32, f32) {
    (r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

fn pill(pxm: &mut Pixmap, r: R, color: [u8; 4]) {
    let (x, y, w, h) = rf(r);
    fill(pxm, capsule(x, y, w, h), color);
}

/// Rounded card: 1px border around a filled surface.
fn card(pxm: &mut Pixmap, r: R, radius: f32) {
    let (x, y, w, h) = rf(r);
    fill(pxm, rounded_rect(x, y, w, h, radius), BORDER);
    fill(pxm, rounded_rect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, radius - 1.0), CARD);
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "2026-10-07 15:40:12" -> "15:40" today, "10-07 15:40" otherwise.
fn fmt_when(when: &str) -> String {
    let today = &crate::win::local_time()[..10];
    match (when.get(..10), when.get(11..16), when.get(5..16)) {
        (Some(day), Some(time), _) if day == today => time.into(),
        (_, _, Some(date)) => date.into(),
        _ => when.into(),
    }
}
