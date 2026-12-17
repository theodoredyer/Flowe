//! Tray icon (StatusNotifierItem): the "F" badge. Dark = ready, red = recording, grey = loading,
//! amber = error, faint = paused.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};

use crate::{icon, win};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Loading,
    Ready,
    Recording,
    Error,
    Paused,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Open,
    TogglePause,
    OpenLog,
    Quit,
}

struct Item {
    icons: [Vec<ksni::Icon>; 5], // indexed by Status
    status: Status,
    tip: String,
    send: Box<dyn Fn(Command) + Send>,
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "flowe".into()
    }
    fn title(&self) -> String {
        "Flowe".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons[self.status as usize].clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.tip.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.send)(Command::Open);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, cmd: Command| {
            StandardItem { label: label.into(), activate: Box::new(move |t: &mut Self| (t.send)(cmd)), ..Default::default() }.into()
        };
        vec![
            item("Open Flowe", Command::Open),
            item(if self.status == Status::Paused { "Resume listening" } else { "Pause listening" }, Command::TogglePause),
            MenuItem::Separator,
            item("Open log", Command::OpenLog),
            item("Quit", Command::Quit),
        ]
    }
}

pub struct Tray {
    handle: Option<Handle<Item>>,
    status: Status,
    tip: String,
}

impl Tray {
    pub fn new(send: impl Fn(Command) + Send + 'static) -> Self {
        let styles: [([u8; 4], u8); 5] = [
            ([113, 113, 122, 255], 255), // loading
            (icon::INK, 255),            // ready
            ([239, 68, 68, 255], 255),   // recording
            ([245, 158, 11, 255], 255),  // error
            ([113, 113, 122, 255], 120), // paused
        ];
        let icons = styles.map(|(bg, alpha)| [22, 32, 48].into_iter().filter_map(|n| icon::badge(n, bg, alpha)).map(argb).collect());
        let (status, tip) = (Status::Loading, "Flowe".to_string());
        let item = Item { icons, status, tip: tip.clone(), send: Box::new(send) };
        // At login we may be up before the panel is; the icon then appears once the panel does.
        let handle = item.assume_sni_available(true).spawn().map_err(|e| win::log(&format!("no tray icon: {e}"))).ok();
        Self { handle, status, tip }
    }

    pub fn set(&mut self, status: Status, tip: &str) {
        if status == self.status && tip == self.tip {
            return;
        }
        (self.status, self.tip) = (status, tip.into());
        if let Some(h) = &self.handle {
            h.update(|t| (t.status, t.tip) = (status, tip.into()));
        }
    }
}

fn argb(px: tiny_skia::Pixmap) -> ksni::Icon {
    let data = px
        .pixels()
        .iter()
        .flat_map(|p| {
            let p = p.demultiply();
            [p.alpha(), p.red(), p.green(), p.blue()]
        })
        .collect();
    ksni::Icon { width: px.width() as i32, height: px.height() as i32, data }
}
