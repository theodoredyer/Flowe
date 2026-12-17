//! Bottom-center indicator on X11: click-through, never takes focus. Same behaviour as the
//! Windows overlay.rs; the drawing and morphs are shared (pill.rs). The owner calls `tick` every
//! frame while `running` is set, so a still overlay costs nothing.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use crate::loader::Loader;
pub use crate::pill::{FPS, Idle, View};
use crate::pill::{Pill, demo_level, demo_progress};
use crate::viz::Style;
use crate::x::{Error, X};

/// Length of the preview shown when a style or loader is picked in the dashboard.
const DEMO_SECS: f32 = 2.5;

pub struct Overlay {
    x: Arc<X>,
    win: Window,
    gc: Gcontext,
    pill: Pill,
    /// BGRA copy of the pill's pixels, reused between frames.
    buf: Vec<u8>,
    shown: bool,
    /// What to fall back to when a recording ends.
    idle: View,
    tick: u32,
    /// Frames left in a dashboard preview (0 = real recording or not animating).
    demo: u32,
    /// Something is moving: keep calling `tick`.
    pub running: bool,
}

impl Overlay {
    pub fn new(x: Arc<X>, style: Style, loader: Loader) -> Result<Self, Error> {
        let pill = Pill::new(x.scale, style, loader).ok_or("bad overlay size")?;
        let visual = x.argb_visual().ok_or("no 32-bit visual")?;
        let c = &x.conn;
        let (win, colormap, gc, region) = (c.generate_id()?, c.generate_id()?, c.generate_id()?, c.generate_id()?);
        c.create_colormap(ColormapAlloc::NONE, colormap, x.root, visual)?;
        let aux = CreateWindowAux::new().background_pixel(0).border_pixel(0).colormap(colormap).override_redirect(1);
        c.create_window(32, win, x.root, 0, 0, pill.w as u16, pill.h as u16, 0, WindowClass::INPUT_OUTPUT, visual, &aux)?.check()?;
        c.create_gc(gc, win, &CreateGCAux::new())?;
        c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Flowe overlay")?;
        c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"flowe\0Flowe\0")?;
        c.change_property32(PropMode::REPLACE, win, x.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[x.atoms._NET_WM_WINDOW_TYPE_NOTIFICATION])?;
        // An empty input region lets every click through.
        c.xfixes_query_version(5, 0)?.reply()?;
        c.xfixes_create_region(region, &[])?;
        c.xfixes_set_window_shape_region(win, x11rb::protocol::shape::SK::INPUT, 0, 0, region)?;
        xfixes::destroy_region(c, region)?;
        c.flush()?;
        Ok(Self { win, gc, pill, buf: Vec::new(), shown: false, idle: View::Hidden, tick: 0, demo: 0, running: false, x })
    }

    pub fn view(&self) -> View {
        self.pill.view()
    }

    pub fn set_style(&mut self, style: Style) {
        self.pill.viz.style = style;
        self.pill.viz.reset();
    }

    pub fn set_loader(&mut self, loader: Loader) {
        self.pill.set_loader(loader);
    }

    /// Plays a short preview of the current style with synthetic speech.
    pub fn demo(&mut self) {
        self.set(View::Recording);
        self.demo = (FPS * DEMO_SECS) as u32;
    }

    /// Plays a short preview of the current loader with made-up progress.
    pub fn demo_loader(&mut self) {
        self.pill.viz.reset(); // fresh colours, as a real recording would have
        self.set(View::Transcribing);
        self.demo = (FPS * DEMO_SECS) as u32;
    }

    /// What to show when nothing is happening; `None` (paused) shows nothing at all.
    /// Applies immediately unless a recording or preview is in progress.
    pub fn set_idle(&mut self, idle: Option<Idle>) {
        self.idle = idle.map_or(View::Hidden, View::Idle);
        if matches!(self.view(), View::Hidden | View::Idle(_)) {
            self.set(self.idle);
        }
    }

    pub fn back_to_idle(&mut self) {
        self.set(self.idle);
    }

    /// Switches view (morphing to it) and starts the animation if it needs one.
    pub fn set(&mut self, view: View) {
        let was = self.view();
        if view == was {
            return;
        }
        self.tick = 0;
        self.demo = 0;
        if view == View::Recording && was != View::Locked {
            self.pill.viz.reset(); // a fresh recording starts calm
        }
        self.pill.show(view);
        if view != View::Hidden {
            self.place(); // also re-raises it over whatever covered us since
            if !self.shown {
                let _ = self.x.conn.map_window(self.win).map(|c| c.ignore_error());
                self.shown = true;
            }
        }
        self.render(0.0);
        self.running = self.pill.animating() || view == View::Flash || (view == View::Hidden && self.shown);
    }

    /// One animation frame, given the mic level and transcription progress (0..1).
    pub fn tick(&mut self, level: f32, progress: f32) {
        self.running = self.advance(level, progress);
    }

    /// Returns false when nothing animates any more.
    fn advance(&mut self, level: f32, progress: f32) -> bool {
        self.tick += 1;
        let (mut level, mut progress) = (level, progress);
        if self.demo > 0 {
            self.demo -= 1;
            if self.demo == 0 {
                self.back_to_idle();
                return true;
            }
            let t = self.tick as f32 / FPS;
            (level, progress) = (demo_level(t), demo_progress(t, DEMO_SECS * 0.9));
        }
        let view = self.view();
        if view == View::Flash && self.tick >= FPS as u32 {
            self.back_to_idle();
            return true;
        }
        if view == View::Transcribing {
            self.pill.progress = progress;
        }
        if self.pill.animating() {
            self.render(level);
            return true;
        }
        if view == View::Hidden && self.shown {
            let _ = self.x.conn.unmap_window(self.win).map(|c| c.ignore_error()); // the dash has faded out
            let _ = self.x.conn.flush();
            self.shown = false;
        }
        view == View::Flash
    }

    /// Bottom-center of the primary monitor, just above the panel.
    pub fn place(&self) {
        let (left, _, right, bottom) = self.x.work_area();
        let x = (left + right - self.pill.w) / 2;
        let y = bottom - self.pill.h - (6.0 * self.x.scale) as i32;
        let aux = ConfigureWindowAux::new().x(x).y(y).stack_mode(StackMode::ABOVE);
        let _ = self.x.conn.configure_window(self.win, &aux).map(|c| c.ignore_error());
        let _ = self.x.conn.flush();
    }

    fn render(&mut self, level: f32) {
        self.pill.paint(level);
        self.buf.clear();
        // Premultiplied RGBA -> BGRA.
        self.buf.extend(self.pill.pixmap.data().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
        let _ = self.x.put_image(self.win, self.gc, 32, self.pill.w as u16, self.pill.h as u16, &self.buf);
    }
}
