<p align="center">
  <img src="crates/ui/assets/logo.png" alt="frame-rust logo" width="96" />
</p>

<h1 align="center">frame-rust</h1>

<p align="center">
  Lightweight, open-source live wallpaper engine for Windows 10 &amp; 11 in Rust — Wallpaper Engine scenes, Live2D, video, web, and apps.
</p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="https://img.shields.io/github/v/release/aliumutidiz/frame-rust?color=2ea043&label=release" alt="Latest Release" /></a>
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20(incl.%2024H2)-0078D4.svg" alt="Platform: Windows 10/11" />
  <img src="https://img.shields.io/badge/rust-edition%202024-orange.svg" alt="Rust Edition 2024" />
</p>

<p align="center">
  <img src="docs/assets/screenshot-ui.png" alt="frame-rust desktop wallpaper manager on Windows 11" width="900" />
</p>

- Plays **Wallpaper Engine scenes**, **videos**, **web pages**, **Live2D models**, and **Windows apps** behind your desktop icons (including Windows 11 24H2).
- Uses a fraction of the RAM and prefers your integrated GPU so games stay unaffected.
- Automatically pauses when a fullscreen/maximized app is active, on battery, or when the screen is locked.
- Free, open-source, and self-contained — no extra runtimes or manual DLL setup required.

---

## Download & Requirements

1. Download **`frame-rust-*-win64-setup.msi`** (installer) or **`frame-rust-*-win64-portable.zip`** from **[GitHub Releases](https://github.com/aliumutidiz/frame-rust/releases/latest)**.
2. Run **`frame-rust.exe`** — hardware-accelerated video (`libmpv-2.dll`, LGPL-2.1) is bundled.

| Content Type | Wallpaper Engine / Steam Required? |
| --- | --- |
| **Video, Image, GIF, Web, Live2D (`.model3.json` / `.zip` / `.7z`), App (`.exe`), Free Sources** (Wallhaven, NASA, Wikimedia, MotionBGs, Wallsflow) | **No** — works standalone out of the box |
| **YouTube URL Import & Stream** | **Optional external `yt-dlp`** — not bundled; install separately (e.g. `winget install yt-dlp.yt-dlp`) or set `FRAME_YTDLP_PATH`. Supports zero-disk direct streaming (long videos & livestreams, via `libmpv-2.dll`) and local download & save (optional `ffmpeg` for HD/4K audio merging) |
| **Wallpaper Engine Scene (`.pkg` / `scene.json`) & Steam Workshop** | **Yes** — requires Wallpaper Engine installed on Steam (stock shaders and subscribed items are loaded from your local Steam install at runtime) |

---

## Benchmarks

Measured on **Windows 11 Pro Build 26200** (`AMD Ryzen 9 8945H`, `AMD Radeon 780M` iGPU, `RTX 4070` dGPU idle at `0%`), **1920x1080 @ 30 FPS**, release build.

<p align="center">
  <img src="docs/assets/benchmark-memory.svg" alt="frame-rust vs Wallpaper Engine Memory Footprint" width="860" />
</p>

<p align="center">
  <img src="docs/assets/benchmark-gpu.svg" alt="frame-rust GPU Engine Load and Cold Scene Load Latency" width="860" />
</p>

### Scene Memory & Load Time

| Scene (Steam Workshop) | Working Set RAM | Private Commit | Cold Load (`1080p`) |
| --- | ---: | ---: | ---: |
| **In The Early Morning Forest** (`1959836574`, 11 particle systems) | **18.3 MB** | 145.2 MB | 261 ms |
| **Cat with Headphones on Roof** (`3477054430`, 4× 3D `.mdl`) | **31.4 MB** | 169.8 MB | 314 ms |
| **LoFi/Chill — Cozy Dreams** (`2447397404`, 27 effects, clock, MP3) | **36.7 MB** | 242.0 MB | 353 ms |
| **Stray Feline** (`3085606089`, 9 effects, 21-bone puppet, audio FFT, SMTC) | **44.9 MB** | 226.0 MB | 527 ms |
| *Baseline: Wallpaper Engine `wallpaper64.exe` (same machine, Stray Feline)* | *202.3 MB* | *308.6 MB* | — |

### System Overhead

| Condition | Measured Value | Notes |
| --- | ---: | --- |
| Closed to system tray | **10.7 MB** WS / **2.0 MB** Private | UI destroys WebView2 on close (`0 MB` browser RAM); worker keeps running |
| Fullscreen or maximized app active | **0% GPU** | Automatic per-monitor pause |
| Discrete GPU on hybrid laptops | **0% dGPU** | Prefers iGPU (`LowPower`) by default; high-perf mode optional |
| Stock WE GLSL → WGSL compilation | **488 / 488** | Compiles to valid WGSL with disk caching; visual quirks can still occur (see below) |
| Web wallpaper GPU overhead (`30 FPS`) | **-70% WebView2 / -77% DWM** | Timer-paced `rAF` cap + frozen frame while paused |

<details>
<summary>How the low footprint works &amp; how to reproduce</summary>

- **Direct GPU block-compressed textures**: `BC1`/`BC2`/`BC3` `.tex` files upload directly to VRAM without expanding 4–8× into `RGBA8`.
- **Pooled render targets & dirty-skip uniforms**: Effect buffers are reused across passes and uniform uploads are skipped when unchanged.
- **Persistent shader cache & parallel texture decoding**: Translated WGSL is cached under `%LOCALAPPDATA%\frame-rust\shader-cache\`.
- **On-demand UI**: Closing the manager window frees WebView2 completely while the isolated wallpaper worker stays active.

```powershell
cargo build --release -p frame-ui -p frame-tools
.\target\release\frame-tools.exe render-scene "<workshop-dir>\3085606089" --out tests\output\bench.png --size 1920x1080 --time 1.0
.\target\release\frame-tools.exe run-wallpaper 3085606089 --fps 30 --no-pause --no-tray --seconds 10
.\target\release\frame-ui.exe --minimized --no-restore
```

</details>

---

## Supported Formats & Features

| Format | Support |
| --- | --- |
| **Scene (2D & 3D)** | `.pkg`, `.tex`, `.mdl` assets; multi-pass effects, particles, skeletal puppet warp, 3D models, `rquickjs` SceneScript, WASAPI stereo audio reactivity, Windows media info (SMTC), and Workshop presets. |
| **Video & Image** | Hardware-decoded `MP4`, `MKV`, `WebM`, `MOV`, `AVI`, `GIF`, `PNG`, `JPG`, `WebP` via bundled `libmpv-2.dll`, with alignment modes and `0.25×–2.0×` playback speed. |
| **Web (HTML/JS)** | Sandboxed WebView2 host with Wallpaper Engine JS API compatibility (properties, audio spectrum, media metadata) and FPS capping. |
| **Live2D** | Native Rust Cubism 3/4/5 (`.model3.json`, or drag-and-drop `.zip`/`.7z`) with clipping masks, physics, breathing, eye blink, idle animations, cursor tracking, and click hit-areas. |
| **Application (`.exe`)** | Embeds Windows apps behind desktop icons and terminates them cleanly on exit via a Win32 Job Object. |
| **YouTube (external `yt-dlp`)** | Zero-disk **Direct Stream** (long videos & livestreams via `libmpv-2.dll`, auto-refresh & retry backoff) or local **Download & Save** (`720p`–`4K`, silent by default or optional audio). `yt-dlp` is not bundled. |

**Desktop App Highlights:**
- Native Windows 11 look (Mica titlebar, system accent color, mixed-DPI support, dark tray menu).
- **Per-Monitor**, **Clone**, and **Span** layouts, custom playlists, and global hotkeys (`Ctrl+Alt+P` Pause, `Ctrl+Alt+M` Mute, `Ctrl+Alt+N` Next).
- **Windows screen saver** that plays any wallpaper from your library (**Set as Screen Saver** in the wallpaper panel).
- **Quality presets** (`Low / Medium / High / Ultra`), **per-app rules** (`Pause / KeepRunning / Mute`), and built-in auto-updates.

---

## Known Limitations

- **Complex Scene shaders & effects:** Compiling all 488 stock shaders to WGSL does not guarantee identical visuals on every Workshop item. Some multi-pass effects, custom GLSL shaders, or blending/lighting edge cases may look different from Wallpaper Engine.
- **3D lighting, shadows & SSAO:** Real-time shadows and SSAO are simplified compared to native Wallpaper Engine and can be toggled off in Quality settings if a 3D scene renders artifacts.
- **Live2D & Web boundaries:** Only Cubism 3/4/5 (`.model3.json` / `.moc3`) models are supported (legacy Cubism 2 `.moc` is not). Web wallpapers rely on documented WE Web APIs inside WebView2.
- **Reporting broken wallpapers:** If a wallpaper renders incorrectly or fails to load, please open an [issue](https://github.com/aliumutidiz/frame-rust/issues) with the Workshop ID (or file format) and a screenshot.

---

## Star History

<a href="https://www.star-history.com/?repos=aliumutidiz%2Fframe-rust&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&theme=dark&legend=top-left" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
 </picture>
</a>

---


## Building from Source & CLI

Requires Windows 10/11, the **Rust** stable toolchain (Edition 2024), and MSVC Build Tools:

```powershell
# Builds the desktop app (target\release\frame-ui.exe, packaged as frame-rust.exe in releases)
# and the wallpaper worker/CLI (target\release\frame-tools.exe)
cargo build --release -p frame-ui -p frame-tools

# Launch the desktop app
.\target\release\frame-ui.exe
```

<details>
<summary>CLI commands (<code>frame-tools</code>) &amp; Workspace Layout</summary>

```powershell
# List discovered Steam Workshop and local wallpapers
.\target\release\frame-tools.exe list-library

# Run a Scene, Video, Web, Live2D, or Application wallpaper directly
.\target\release\frame-tools.exe run-wallpaper 3085606089 --fps 30 --save
.\target\release\frame-tools.exe run-live2d path\to\Model.model3.json --fps 30

# Render a frame off-screen and diff against a reference PNG
.\target\release\frame-tools.exe render-scene <scene-dir> --out tests\output\cand.png --size 1920x1080
.\target\release\frame-tools.exe render-live2d <model3-or-dir> --out tests\output\live2d.png
.\target\release\frame-tools.exe compare reference.png tests\output\cand.png --diff-out tests\output\diff.png

# Inspect .pkg / .tex files or audit WE shader compilation
.\target\release\frame-tools.exe pkg-extract scene.pkg out_dir
.\target\release\frame-tools.exe tex-to-png material.tex out_dir
.\target\release\frame-tools.exe shader-audit

# Run workspace CI checks (fmt, clippy -D warnings, tests)
cargo xtask ci
```

```text
frame-rust/
├── crates/
│   ├── desktop-host/  Win32 Progman/WorkerW embedding (Win 10 & 11 24H2), DPI, pause policy, tray
│   ├── pkg/           Clean-room .pkg, .tex (LZ4/BC1-3/TEXS), and .mdl parsers
│   ├── scene/         project.json / scene.json models, Steam library scanner, settings persistence
│   ├── render/        wgpu DX12 renderer, GLSL->naga->WGSL translator, particles, puppet warp, 3D, Live2D
│   ├── script/        rquickjs SceneScript sandbox
│   ├── audio/         WASAPI stereo FFT, WinRT SMTC media monitor, scene audio playback
│   ├── video/         Dynamic libmpv-2.dll wrapper (D3D11VA)
│   ├── web/           WebView2 host + WE Web API compatibility shim
│   ├── ui/            Desktop app (Win32 + on-demand WebView2), Discover/Workshop client, updater
│   └── tools/         Isolated wallpaper worker & diagnostic CLI
├── installer/         WiX v5 Windows Installer (.msi)
├── xtask/             Workspace CI runner
└── docs/              Format notes (docs/formats/), research, and manual test checklists
```

</details>

---

## License & Disclaimer

- **Dual-licensed** under [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
- **Clean-room & no proprietary assets:** All file parsers and shader translation rules are written from scratch in Rust from independent format notes ([`docs/formats/`](docs/formats/)). No GPL code, Wallpaper Engine assets/shaders, or Live2D Cubism SDK binaries are bundled or redistributed.
- **Trademark notice:** `frame-rust` is an independent open-source project and is **not affiliated with, endorsed by, or associated with** Wallpaper Engine, Steam, Valve Corporation, or Live2D Inc.
