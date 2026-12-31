<p align="center"><img src="assets/icon.png" width="128" alt="FPSense icon"></p>

# FPSense

A timer, performance overlay and crash recorder for people who test games on Windows. Written in Rust, one exe, no installer.

[Tiếng Việt](README.vi.md)

![The overlay with its graphs](docs/overlay.png)

FPSense writes what it measures to disk every second. When the computer goes down, the last record tells when it happened, what was running and how hot the GPU was.

## Features

- **Overlay.** Play time, FPS, CPU, RAM, GPU load and GPU temperature, with graphs of the last 60 seconds. Six themes, three layouts, and it can be locked so that clicks pass through.
- **Follows a game.** Pick a process such as `gtav.exe` and the clock shows how long it has been running, counted from its real start. It picks the game up again when you restart it.
- **Sessions.** Every test run has its own log. End one with a button or hotkey, or let it end by itself 10 seconds after the game closes, so that late crash reports from Windows are still included.
- **Crash recorder.** Logs application crashes, GPU driver resets, hardware (WHEA), disk and out-of-memory errors as Windows reports them.
- **Blue screens and power loss.** After the next start it reads the Windows event log and adds the stop code, a likely cause and the last measurements to the log of the interrupted session.
- **Performance per session.** Charts, 1% low and a CSV file for every run.

![The Overlay tab](docs/window.png)

The interface is in Vietnamese only for now.

## Requirements

- Windows 10 or 11, 64-bit. The blurred glass window needs Windows 11 22H2; elsewhere it is meant to be opaque, which has not been tested yet.
- GPU load, temperature and VRAM need an NVIDIA card.
- FPS counting needs administrator rights, because Windows only shares frame events with administrators. It is off by default, and only that part runs elevated.

## Limits

- **Exclusive fullscreen** can hide the overlay. FPSense warns you when it does. Use borderless mode, or turn on output through [RivaTuner Statistics Server](https://www.guru3d.com/download/rtss-rivatuner-statistics-server-download/).
- **CPU temperature** is not available: reading it needs a kernel driver.
- FPSense does not inject into games or hook them. RTSS does, and some anti-cheat systems may object to it.
- RTSS output has been tested against a simulation of its shared memory, not yet against RTSS itself.

## Privacy

Logs and measurements stay in the `logs` folder next to the exe, or in `%LOCALAPPDATA%\FPSense\logs` if that folder is not writable. FPSense makes no network connections.

## Build

You need [Rust](https://rustup.rs) with the MSVC toolchain and the Windows SDK.

```powershell
cargo test
```

```powershell
cargo build --release
```

The result is `target\release\fpsense.exe`.

## How it works

One exe runs as several processes, so that a graphics driver reset cannot take the recorder down with it.

| Process | Job |
|---|---|
| `fpsense.exe` | Clock, recorder, overlay, hotkeys and tray icon. Uses no GPU. |
| `--ui` | The window, drawn with [egui](https://github.com/emilk/egui) |
| `--sensors` | CPU, RAM and GPU readings |
| `--fps` | Counts frames through Event Tracing for Windows, elevated |

They share a small block of memory for the current state. Settings live in `logs\config.ini`, which only the first process writes.

## License

[MIT](LICENSE). FPSense is built with egui and eframe, windows-sys and other crates, most of them under MIT or Apache 2.0. egui also embeds the fonts Ubuntu Light, Hack, Noto Emoji and emoji-icon-font, which have their own licenses.
