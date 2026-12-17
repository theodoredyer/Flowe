<div align="center">

# Flowe

**Hold Ctrl+Win, talk, let go. Your words are pasted where your cursor is.**

Local push-to-talk dictation for Windows (and [Linux](#linux)), powered by NVIDIA Parakeet on your own GPU.<br>
No cloud, no account, no usage limits.

<img src="docs/flow.gif" width="520" alt="The idle dash above the taskbar turns into a recording pill with a moving plasma visualization, locks hands-free, transcribes, and returns to idle">

</div>

## Why

Wispr Flow has usage limits and FluidVoice is Mac-only. Flowe does the one thing they do,
locally:

- **Fast and private.** Parakeet TDT 0.6B v2 runs through ONNX Runtime + DirectML on any Windows
  GPU (no CUDA needed, CPU fallback). A 10 s clip transcribes in ~0.3 s on an RTX 4070.
- **Weightless when idle.** One ~22 MB Rust exe. The mic is closed and no timers run, so CPU sits at
  0.00% until you press the hotkey. Pausing unhooks even the keyboard.
- **Out of the way.** A tiny dash above the taskbar says it's listening. It becomes a pill while you
  talk, with soft keyboard clicks on start, stop and lock (four packs of real CC0 recordings to
  pick from).

## Pick your visualization

Each one reacts to your voice, scales itself to how loud you talk, and settles the moment you stop.

| | |
|:-:|:-:|
| <img src="docs/waves.gif" width="380" alt="Waves visualization"><br>**Waves**: level bars | <img src="docs/liquid.gif" width="380" alt="Liquid visualization"><br>**Liquid**: spring-physics water with splashes |
| <img src="docs/plasma.gif" width="380" alt="Plasma visualization across three recordings, each in different colours"><br>**Plasma**: new random colours every recording | <img src="docs/lava.gif" width="380" alt="Lava lamp visualization"><br>**Lava lamp**: merging glowing blobs |

Red dot = recording, amber padlock = locked hands-free. Pick a style in the dashboard to preview it.

The pill springs out of the dash when you start, squeezes down while it transcribes, and zooms
back into the dash once the text is pasted. What it shows while transcribing is up to you
("Loading" in the dashboard):

| | |
|:-:|:-:|
| <img src="docs/loader-progress.gif" width="380" alt="Progress bar loader"><br>**Progress**: fills with the real progress (decoding is tracked step by step) | <img src="docs/loader-shimmer.gif" width="380" alt="Shimmer loader"><br>**Shimmer**: flowing colour with a sweeping sheen |
| <img src="docs/loader-comet.gif" width="380" alt="Comet loader"><br>**Comet**: a glowing comet circling the pill | <img src="docs/loader-dots.gif" width="380" alt="Dots loader"><br>**Dots**: three dots riding a soft wave |

## Controls

| Keys | What happens |
|---|---|
| Hold **Ctrl+Win** | records while held, pastes when you let go |
| ...then tap **Space** | locks: keeps recording hands-free; press Ctrl+Win again to stop |
| **Esc** while locked | cancels |
| Ctrl+Win + any other key | cancels and passes through, so Ctrl+Win+Left etc. still work |

Taps under 0.3 s are ignored, and a forgotten locked recording stops itself after 5 minutes.
The transcript also stays on the clipboard.

**Dashboard** (opens on launch, or click the tray badge): pause/resume, recording history
(double-click a row to copy it again), word counts and usage stats, indicator style, loader, sound pack and sounds on/off.

## Linux

There's a Linux version too (X11, tested on a Steam Deck in desktop mode) with the same pill,
visualizations, sounds and dashboard. What's different:

- **One key instead of Ctrl+Win**, so it fits on a single button. Hold **F9** to talk, or tap it to
  lock hands-free and press it again to stop. **Space** while holding also locks, **Esc** cancels.
  Put another key in `~/.local/share/flowe/hotkey.txt` (e.g. `Ctrl+Alt+D`) and restart Flowe.
- **Runs on the CPU** with the int8 model: ~650 MB to download and about 1 GB of RAM while loaded,
  which is while you use it and for five minutes after. Files live in `~/.local/share/flowe/`.

Building needs Rust, a C++ toolchain, and the ALSA and OpenSSL headers
(`build-essential pkg-config libasound2-dev libssl-dev` on Debian/Ubuntu):

```sh
cargo build --release --bin flowe-linux
./download-model.sh
./install.sh --startup   # app menu entry, and start with the desktop; --uninstall removes both
```

SteamOS has no compiler, so build in a container whose glibc is no newer than the system's:
`distrobox create --name flowe-build --image ubuntu:24.04`. On the Deck, set a back button to F9 in
Steam's desktop layout. Run the tests with `cargo test --bin flowe-linux`.

## Install (Windows)

Building needs Rust and the MSVC build tools:
`winget install Rustlang.Rustup Microsoft.VisualStudio.2022.BuildTools` (with the "Desktop development with C++" workload).

```powershell
cargo build --release
.\download-model.ps1   # 2.4 GB from Hugging Face -> %LOCALAPPDATA%\Flowe\model
.\install.ps1          # copies the exe to %LOCALAPPDATA%\Flowe, adds a Start Menu entry, launches
```

Then press the Windows key and type "Flowe". Quit Wispr Flow first (or change its hotkey), or both
will react to Ctrl+Win.

- `.\install.ps1 -Startup` also launches Flowe hidden at sign-in. `.\install.ps1 -Uninstall` removes the shortcuts.

<details>
<summary><b>Files, notes and dev commands</b></summary>

**`%LOCALAPPDATA%\Flowe\`**

- `model\`: the ONNX model.
- `history.tsv`: your recordings (time, audio length, transcription time, words, text). "Clear history" deletes it.
- `flowe.log`: timings and errors only, never transcript text.
- `settings.txt`: indicator style, loader and sounds.
- `pace.txt`: how long recent transcriptions took, so the progress bar can predict the next one.

**Notes**

- About 60 MB of RAM while idle. The speech model (~2.8 GB) loads a second into a recording, while
  you talk, and unloads after a minute unused. A recording under ~3 s right after a quiet spell
  can wait a couple of seconds for it.
- Apps running as Administrator only receive the paste if Flowe runs elevated too.

**Dev commands**

- `cargo test`: runs the unit tests.
- `cargo run --release --bin mkicon`: regenerates the app icon.
- `cargo run --release --features demo --bin demo`: re-renders the GIFs above with the real overlay code.

**Credits**

- `assets/nemo128.onnx` (mel preprocessor) comes from [onnx-asr](https://github.com/istupakov/onnx-asr), MIT.
- The model export is [istupakov/parakeet-tdt-0.6b-v2-onnx](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx), CC-BY-4.0.

</details>
