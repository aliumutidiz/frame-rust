# Build từ mã nguồn

**Windows** 10 hoặc 11, Rust stable (edition 2024) và các công cụ build MSVC:

```powershell
cargo build --release -p frame-ui -p frame-tools
.\target\release\frame-ui.exe
```

**Linux**, với Rust stable (gói cho Ubuntu. Xem [hướng dẫn build Linux](linux.vi.md) cho Arch, Fedora và các hệ thống khác).

```sh
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libwebkit2gtk-4.1-dev libgtk-3-dev libmpv2
linux/packaging/build-deb.sh   # dist/frame-rust_<version>_amd64.deb
```

<details>
<summary>Công cụ dòng lệnh và cấu trúc dự án</summary>

```powershell
.\target\release\frame-tools.exe list-library
.\target\release\frame-tools.exe run-wallpaper 3085606089 --fps 30 --save
.\target\release\frame-tools.exe render-scene <scene-dir> --out frame.png --size 1920x1080
.\target\release\frame-tools.exe compare reference.png frame.png --diff-out diff.png
.\target\release\frame-tools.exe pkg-extract scene.pkg out_dir
.\target\release\frame-tools.exe tex-to-png material.tex out_dir
cargo xtask ci   # fmt, clippy and tests
```

```text
crates/
├── desktop-host/  windows behind the desktop icons, monitors, pause rules, tray
├── pkg/           clean-room .pkg, .tex and .mdl parsers
├── scene/         project.json and scene.json, Steam library, settings
├── render/        wgpu renderer, GLSL to WGSL, particles, puppets, 3D, Live2D
├── script/        SceneScript (QuickJS)
├── audio/         audio spectrum, media sessions, scene sound
├── video/         libmpv playback
├── web/           WebView2 and WebKitGTK hosts, Wallpaper Engine web API
├── ui/            the desktop app
└── tools/         wallpaper worker and command line tools
linux/             GNOME Shell extension, packaging and test scripts
```

</details>
