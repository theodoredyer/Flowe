//! flowe for Linux (X11): hold F9, talk, let go -> local Parakeet transcribes, copies and pastes.
//!
//! The counterpart of ../main.rs. Everything happens on this thread, driven by one channel that
//! the X11 reader, speech thread, mic, tray and single-instance socket all send to; when nothing
//! is pending it just blocks, so idle costs nothing.

#[path = "../asr.rs"]
mod asr;
#[path = "../audio.rs"]
mod audio;
#[path = "../draw.rs"]
mod draw;
#[path = "../history.rs"]
mod history;
mod hotkey;
#[path = "../icon.rs"]
mod icon;
#[path = "../loader.rs"]
mod loader;
mod overlay;
#[path = "../pill.rs"]
mod pill;
#[path = "../settings.rs"]
mod settings;
#[path = "../sound.rs"]
mod sound;
mod text;
mod tray;
mod ui;
#[path = "../viz.rs"]
mod viz;
#[path = "sys.rs"]
mod win;
mod x;

use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::process::Command as Process;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;

use history::{Entry, History};
use hotkey::{Action, Hotkey};
use overlay::{Idle, Overlay, View};
use settings::Settings;
use tray::{Command, Status, Tray};
use ui::{Ui, UiEvent};
use x::{Clipboard, X};

const FRAME: Duration = Duration::from_micros(16_667);
/// How long into a recording the model starts loading (the hotkey does nothing else, so anything
/// longer than a tap is a real recording), and how often a long one keeps it from unloading.
const WARM_AFTER: Duration = Duration::from_millis(300);
const KEEP_WARM: Duration = Duration::from_secs(30);
/// The model takes ~1.5 GB of RAM while loaded, so it's dropped after this long unused.
const MODEL_IDLE: Duration = Duration::from_secs(5 * 60);
const NOTICE: Duration = Duration::from_millis(1500);
/// How long to wait for held keys to be released before pasting anyway.
const PASTE_WAIT: Duration = Duration::from_secs(3);

enum Msg {
    X(Event),
    /// The X server went away (logout).
    Gone,
    Asr(AsrMsg),
    AutoStop,
    Tray(Command),
    /// Another launch of Flowe: bring up the dashboard.
    Show,
}

enum Job {
    /// A recording started: load the model now if it was unloaded.
    Warm,
    Transcribe(Vec<f32>, u32),
}

enum AsrMsg {
    Ready,
    LoadFailed,
    Transcribed(Entry),
    Empty,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Model {
    Loading,
    Ready,
    Failed,
}

struct App {
    x: Arc<X>,
    send: mpsc::Sender<Msg>,
    recorder: audio::Recorder,
    overlay: Overlay,
    tray: Tray,
    ui: Ui,
    clipboard: Clipboard,
    hotkey: Hotkey,
    hotkey_name: String,
    /// Another app owns our key.
    hotkey_taken: bool,
    history: History,
    jobs: mpsc::Sender<Job>,
    /// The running transcription's progress, written by the speech thread.
    progress: Arc<asr::SharedProgress>,
    model: Model,
    recording: bool,
    paused: bool,
    settings: Settings,
    // Timers: when each is next due.
    frame_at: Option<Instant>,
    warm_at: Option<Instant>,
    notice_until: Option<Instant>,
    /// (next check, give up waiting for keys to be released)
    paste_at: Option<(Instant, Instant)>,
}

impl App {
    fn progress(&self) -> f32 {
        self.progress.lock().ok().and_then(|p| p.as_ref().map(asr::Progress::fraction)).unwrap_or(0.0)
    }

    /// Push the current state to the tray icon, tooltip, idle dash and dashboard header.
    fn sync(&mut self) {
        let key = &self.hotkey_name;
        let ready_tip = format!("Flowe - hold {key} to talk, tap it to lock");
        let (status, tip, text, button, idle) = if self.paused {
            (Status::Paused, "Flowe - paused".into(), format!("Paused. {key} does nothing until you resume."), "Resume", None)
        } else if self.recording {
            (Status::Recording, ready_tip, "Recording…".into(), "Pause", Some(Idle::Ready))
        } else if self.hotkey_taken {
            let text = format!("Another app is using {key}. Close it, then pause and resume Flowe.");
            (Status::Error, format!("Flowe - {key} is taken by another app"), text, "Pause", Some(Idle::Error))
        } else {
            match self.model {
                Model::Loading => (Status::Loading, "Flowe - starting...".into(), "Starting…".into(), "Pause", Some(Idle::Loading)),
                Model::Failed => (
                    Status::Error,
                    "Flowe - model failed to load (see log)".into(),
                    "The speech model failed to load. Open the log from the tray menu.".into(),
                    "Pause",
                    Some(Idle::Error),
                ),
                Model::Ready => (Status::Ready, ready_tip, format!("Listening. Hold {key} to talk, or tap it to lock."), "Pause", Some(Idle::Ready)),
            }
        };
        self.tray.set(status, &tip);
        self.ui.set_status(status, &text, button);
        self.overlay.set_idle(idle);
    }

    fn set_paused(&mut self, paused: bool) {
        if paused && self.recording {
            self.on_action(Action::Cancel);
        }
        self.paused = paused;
        self.take_hotkey(!paused);
        self.sync();
    }

    fn take_hotkey(&mut self, on: bool) {
        let result = self.hotkey.set_enabled(on);
        if let Err(e) = &result {
            win::log(&format!("hotkey {}: {e}", self.hotkey_name));
        }
        self.hotkey_taken = result.is_err();
    }

    fn on_action(&mut self, action: Action) {
        match action {
            Action::Start => {
                let send = self.send.clone();
                let on_full = move || {
                    let _ = send.send(Msg::AutoStop);
                };
                let t = Instant::now();
                if let Err(e) = self.recorder.start(sound::start_guard_ms(), on_full) {
                    win::log(&format!("mic error: {e}"));
                    self.hotkey.reset();
                    self.overlay.set(View::Flash);
                    return;
                }
                win::log(&format!("mic open in {}ms", t.elapsed().as_millis()));
                sound::start();
                self.warm_at = Some(Instant::now() + WARM_AFTER);
                self.recording = true;
                self.overlay.set(View::Recording);
            }
            Action::Lock => {
                let guard = sound::lock();
                self.recorder.mute(guard);
                self.overlay.set(View::Locked);
            }
            Action::Stop => self.stop(),
            Action::Cancel => {
                self.warm_at = None;
                self.recording = false;
                drop(self.recorder.stop());
                self.overlay.back_to_idle();
            }
        }
        self.sync();
    }

    fn stop(&mut self) {
        if !self.recording {
            return;
        }
        // A Transcribe job loads the model itself if it isn't already.
        self.warm_at = None;
        self.recording = false;
        let (audio, rate) = self.recorder.stop();
        sound::stop();
        win::log(&format!("stop: {:.1}s audio, level {:.3}", audio.len() as f32 / rate as f32, audio::rms(&audio)));
        let too_short = audio.len() < rate as usize * 3 / 10;
        if self.model == Model::Failed {
            // Nobody will ever consume the job; don't let recordings pile up in memory.
            self.overlay.set(View::Flash);
        } else if too_short || self.jobs.send(Job::Transcribe(audio, rate)).is_err() {
            self.overlay.back_to_idle();
        } else {
            self.overlay.set(View::Transcribing);
        }
        self.sync();
    }

    fn on_asr(&mut self, msg: AsrMsg) {
        match msg {
            AsrMsg::Ready => self.model = Model::Ready,
            AsrMsg::LoadFailed => self.model = Model::Failed,
            AsrMsg::Transcribed(entry) => {
                self.copy(entry.text.clone() + " ");
                // With a fake mic (dev testing) only the clipboard is set: never type into whatever is focused.
                if std::env::var_os("FLOWE_FAKE_MIC").is_none() {
                    let now = Instant::now();
                    self.paste_at = Some((now, now + PASTE_WAIT));
                }
                self.ui.prepend(&entry);
                self.history.push(entry);
                self.ui.set_stats(&self.history);
                if !self.recording {
                    self.overlay.back_to_idle();
                }
            }
            AsrMsg::Empty | AsrMsg::Failed => {
                if !self.recording {
                    self.overlay.set(View::Flash);
                }
            }
        }
        self.sync();
    }

    fn copy(&mut self, text: String) {
        if let Err(e) = self.clipboard.set(text) {
            win::log(&format!("clipboard: {e}"));
        }
    }

    /// Nothing real (recording or transcribing) is on the overlay, so a preview can take it.
    fn overlay_free(&self) -> bool {
        !self.recording && (matches!(self.overlay.view(), View::Hidden | View::Idle(_)) || self.progress.lock().is_ok_and(|p| p.is_none()))
    }

    fn on_ui(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::TogglePause => return self.set_paused(!self.paused),
            UiEvent::ClearHistory => {
                self.history.clear();
                self.ui.rebuild(&self.history);
                return;
            }
            UiEvent::Copy(text) => {
                self.copy(text);
                self.ui.set_notice(Some("Copied to clipboard"));
                self.notice_until = Some(Instant::now() + NOTICE);
                return;
            }
            UiEvent::SetStyle(style) => {
                self.settings.style = style;
                self.overlay.set_style(style);
                if self.overlay_free() {
                    self.overlay.demo(); // show what it looks like
                }
            }
            UiEvent::SetLoader(loader) => {
                self.settings.loader = loader;
                self.overlay.set_loader(loader);
                if self.overlay_free() {
                    self.overlay.demo_loader();
                }
            }
            // Picking a pack also turns sounds on.
            UiEvent::SetSound(pack) => (self.settings.sound, self.settings.sounds) = (pack, true),
            UiEvent::ToggleSounds => self.settings.sounds = !self.settings.sounds,
        }
        self.settings.save();
        self.ui.set_prefs(&self.settings);
        sound::set_pack(self.settings.sound);
        sound::set_enabled(self.settings.sounds);
        // Let them hear it, unless the mic is open (there's no guard for a preview).
        if matches!(ev, UiEvent::SetSound(_) | UiEvent::ToggleSounds) && !self.recording {
            sound::preview();
        }
    }

    fn on_x(&mut self, ev: Event) {
        match &ev {
            Event::KeyPress(e) if e.event == self.x.root => self.on_key(e.detail, true, e.time),
            Event::KeyRelease(e) if e.event == self.x.root => self.on_key(e.detail, false, e.time),
            Event::SelectionRequest(e) => {
                let _ = self.clipboard.serve(e);
            }
            // Panel moved/resized or monitors changed: keep the dash just above the panel.
            Event::PropertyNotify(e) if e.window == self.x.root => {
                if e.atom == self.x.atoms._NET_WORKAREA {
                    self.overlay.place();
                }
            }
            Event::RandrScreenChangeNotify(_) => self.overlay.place(),
            Event::Error(e) => win::log(&format!("X11 error: {:?} from {:?}", e.error_kind, e.request_name)),
            _ => {
                if let Some(ev) = self.ui.on_event(&ev) {
                    self.on_ui(ev);
                }
            }
        }
    }

    fn on_key(&mut self, code: u8, down: bool, time: u32) {
        if let Some(action) = self.hotkey.on_key(code, down, time) {
            self.on_action(action);
        }
    }

    /// Returns false to quit.
    fn on_msg(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::X(ev) => self.on_x(ev),
            Msg::Asr(m) => self.on_asr(m),
            Msg::AutoStop => {
                self.hotkey.reset();
                self.stop();
            }
            Msg::Show | Msg::Tray(Command::Open) => self.ui.show(),
            Msg::Tray(Command::TogglePause) => self.set_paused(!self.paused),
            Msg::Tray(Command::OpenLog) => open_log(),
            Msg::Tray(Command::Quit) | Msg::Gone => return false,
        }
        true
    }

    fn on_timers(&mut self, now: Instant) {
        if self.frame_at.is_some_and(|t| now >= t) {
            self.overlay.tick(self.recorder.level(), self.progress());
            // Keep the cadence, but don't rush to catch up after a stall.
            self.frame_at = self.frame_at.map(|t| (t + FRAME).max(now));
        }
        if self.warm_at.is_some_and(|t| now >= t) {
            let _ = self.jobs.send(Job::Warm);
            self.warm_at = Some(now + KEEP_WARM);
        }
        if self.notice_until.is_some_and(|t| now >= t) {
            self.notice_until = None;
            self.ui.set_notice(None);
        }
        if let Some((at, give_up)) = self.paste_at
            && now >= at
        {
            if now < give_up && self.x.keys_held(self.hotkey.key) {
                self.paste_at = Some((now + Duration::from_millis(10), give_up));
            } else {
                self.paste_at = None;
                if let Err(e) = self.x.send_paste() {
                    win::log(&format!("paste: {e}"));
                }
            }
        }
        self.ui.tick(now);
    }

    fn next_deadline(&mut self) -> Option<Instant> {
        self.frame_at = if self.overlay.running { self.frame_at.or_else(|| Some(Instant::now() + FRAME)) } else { None };
        [self.frame_at, self.warm_at, self.notice_until, self.paste_at.map(|p| p.0), self.ui.deadline()].into_iter().flatten().min()
    }

    fn run(&mut self, inbox: &mpsc::Receiver<Msg>) {
        loop {
            // Handle everything that's waiting before painting, so a burst costs one repaint.
            while let Ok(msg) = inbox.try_recv() {
                if !self.on_msg(msg) {
                    return;
                }
            }
            self.on_timers(Instant::now());
            self.ui.paint();
            let _ = self.x.conn.flush();
            let msg = match self.next_deadline() {
                Some(t) => match inbox.recv_timeout(t.saturating_duration_since(Instant::now())) {
                    Ok(m) => m,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                None => match inbox.recv() {
                    Ok(m) => m,
                    Err(_) => return,
                },
            };
            if !self.on_msg(msg) {
                return;
            }
        }
    }
}

fn open_log() {
    if let Ok(mut child) = Process::new("xdg-open").arg(win::data_dir().join("flowe.log")).spawn() {
        std::thread::spawn(move || child.wait()); // reap it
    }
}

fn asr_thread(jobs: mpsc::Receiver<Job>, send: mpsc::Sender<Msg>, progress: Arc<asr::SharedProgress>) {
    let post = |msg: AsrMsg| {
        let _ = send.send(Msg::Asr(msg));
    };
    let dir = win::data_dir().join("model");
    let missing: Vec<_> = asr::MODEL_FILES.iter().filter(|f| !dir.join(f).exists()).collect();
    if !missing.is_empty() {
        win::log(&format!("model files missing from {}: {missing:?} (run download-model.sh)", dir.display()));
        post(AsrMsg::LoadFailed);
        return;
    }
    let load = || -> Option<asr::Parakeet> {
        let t = Instant::now();
        match asr::Parakeet::load(&dir) {
            Ok(mut m) => {
                let _ = m.transcribe(&vec![0.0; 16000], None); // warm-up
                win::log(&format!("model ready in {:.1}s", t.elapsed().as_secs_f32()));
                Some(m)
            }
            Err(e) => {
                win::log(&format!("model load failed: {e}"));
                None
            }
        }
    };
    let mut pace = asr::Pace::load();
    // Nothing is loaded at launch; see WARM_AFTER and MODEL_IDLE.
    let mut model: Option<asr::Parakeet> = None;
    let mut failed = false;
    post(AsrMsg::Ready);

    loop {
        let job = match &model {
            Some(_) => match jobs.recv_timeout(MODEL_IDLE) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    model = None;
                    win::trim_memory();
                    win::log("model unloaded (idle)");
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            },
            None => match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
        };
        if model.is_none() && !failed {
            model = load();
            if model.is_none() {
                failed = true; // a broken install won't fix itself; don't retry every recording
                post(AsrMsg::LoadFailed);
            }
        }
        let Job::Transcribe(audio, rate) = job else { continue };
        let Some(model) = model.as_mut() else {
            post(AsrMsg::Failed);
            continue;
        };
        let t = Instant::now();
        let audio = audio::resample(&audio, rate, 16000);
        let audio_ms = (audio.len() as u64 * 1000 / 16000) as u32;
        let secs = audio_ms as f32 / 1000.0;
        let expect = pace.predict(secs);
        match model.transcribe(&audio, Some((&progress, expect))) {
            Ok((text, took)) => {
                pace.record(secs, took);
                pace.save();
                let latency_ms = t.elapsed().as_millis() as u32;
                // The log only gets numbers; the text itself goes to history.tsv.
                let stages = format!("encode {:.0}+decode {:.0}ms", took.encode * 1000.0, took.decode * 1000.0);
                win::log(&format!("{secs:.1}s audio -> {latency_ms}ms ({stages}), {} chars", text.len()));
                post(if text.is_empty() { AsrMsg::Empty } else { AsrMsg::Transcribed(Entry::new(text, audio_ms, latency_ms)) });
            }
            Err(e) => {
                win::log(&format!("transcription failed: {e}"));
                post(AsrMsg::Failed);
            }
        }
    }
}

/// Listens on a per-user socket. `None` if another Flowe already does; it's asked to show itself.
fn single_instance() -> Option<UnixListener> {
    // SAFETY: getuid can't fail.
    let name = format!("flowe-{}", unsafe { libc::getuid() });
    let addr = SocketAddr::from_abstract_name(name).ok()?;
    match UnixListener::bind_addr(&addr) {
        Ok(l) => Some(l),
        Err(_) => {
            if let Ok(mut s) = UnixStream::connect_addr(&addr) {
                let _ = s.write_all(b"show");
            }
            None
        }
    }
}

fn main() {
    let _ = std::fs::create_dir_all(win::data_dir());
    let Some(listener) = single_instance() else { return };
    win::log("starting");
    if let Err(e) = start(listener) {
        win::log(&format!("fatal: {e}"));
        eprintln!("flowe: {e}");
        std::process::exit(1);
    }
    win::log("exiting");
}

fn start(listener: UnixListener) -> Result<(), x::Error> {
    let (send, inbox) = mpsc::channel();
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name.into()).spawn(f);
    let x = X::connect()?;

    let settings = Settings::load();
    sound::set_enabled(settings.sounds);
    sound::set_pack(settings.sound);
    let hotkey_name = hotkey::configured();
    let history = History::load();
    let mut ui = Ui::new(x.clone(), &hotkey_name)?;
    ui.rebuild(&history);
    ui.set_prefs(&settings);

    let (jobs, jobs_rx) = mpsc::channel();
    let progress = Arc::new(asr::SharedProgress::default());
    let tray_send = send.clone();
    let mut app = App {
        recorder: audio::Recorder::new(),
        overlay: Overlay::new(x.clone(), settings.style, settings.loader)?,
        tray: Tray::new(move |c| {
            let _ = tray_send.send(Msg::Tray(c));
        }),
        ui,
        clipboard: Clipboard::new(x.clone())?,
        hotkey: Hotkey::new(x.clone(), &hotkey_name)?,
        hotkey_name,
        hotkey_taken: false,
        history,
        jobs,
        progress: progress.clone(),
        model: Model::Loading,
        recording: false,
        paused: false,
        settings,
        frame_at: None,
        warm_at: None,
        notice_until: None,
        paste_at: None,
        send: send.clone(),
        x: x.clone(),
    };
    app.take_hotkey(true);
    app.sync();
    if !std::env::args().any(|a| a == "--tray") {
        app.ui.show();
    }

    let s = send.clone();
    spawn("asr", Box::new(move || asr_thread(jobs_rx, s, progress)))?;
    let s = send.clone();
    spawn(
        "x11",
        Box::new(move || {
            while let Ok(ev) = x.conn.wait_for_event() {
                if s.send(Msg::X(ev)).is_err() {
                    return;
                }
            }
            let _ = s.send(Msg::Gone);
        }),
    )?;
    spawn(
        "instance",
        Box::new(move || {
            for mut client in listener.incoming().flatten() {
                let _ = client.set_read_timeout(Some(Duration::from_secs(1)));
                let mut msg = [0; 4];
                if client.read_exact(&mut msg).is_ok() && &msg == b"show" && send.send(Msg::Show).is_err() {
                    return;
                }
            }
        }),
    )?;
    app.run(&inbox);
    Ok(())
}
