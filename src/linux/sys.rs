//! Small system helpers, the Linux counterpart of `win.rs` (the shared modules call it `win`).

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// ~/.local/share/flowe
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("flowe")
}

/// "YYYY-MM-DD HH:MM:SS" in local time.
pub fn local_time() -> String {
    // SAFETY: plain libc calls on locals; localtime_r only writes `t`.
    let t = unsafe {
        let now = libc::time(core::ptr::null_mut());
        let mut t: libc::tm = core::mem::zeroed();
        libc::localtime_r(&now, &mut t);
        t
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
}

pub fn log(msg: &str) {
    let path = data_dir().join("flowe.log");
    // Keep the log from growing forever.
    if std::fs::metadata(&path).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {msg}", local_time());
    }
}

/// Hands freed memory back to the system (glibc otherwise keeps much of an unloaded model).
pub fn trim_memory() {
    // SAFETY: no preconditions.
    unsafe { libc::malloc_trim(0) };
}

/// Plays mono samples on the default output without blocking. Failures only reach the log.
pub fn play_samples(rate: u32, samples: Vec<f32>) -> bool {
    std::thread::Builder::new()
        .name("sound".into())
        .spawn(move || {
            if let Err(e) = play_blocking(rate, samples) {
                log(&format!("sound: {e}"));
            }
        })
        .is_ok()
}

fn play_blocking(rate: u32, samples: Vec<f32>) -> Result<(), String> {
    let device = cpal::default_host().default_output_device().ok_or("no output device")?;
    let config = cpal::StreamConfig { channels: 2, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
    let length = Duration::from_secs_f32(samples.len() as f32 / rate as f32);
    let mut it = samples.into_iter();
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _: &_| {
                for frame in out.chunks_mut(2) {
                    frame.fill(it.next().unwrap_or(0.0));
                }
            },
            |_| {}, // an underrun after the clip ended is expected
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    std::thread::sleep(length + Duration::from_millis(300)); // let the device drain
    Ok(())
}
