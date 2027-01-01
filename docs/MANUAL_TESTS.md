# Manual Test Checklists

Some behaviors cannot be reliably verified in headless or sandboxed agent sessions because they depend on the live interactive Windows Explorer desktop (`Progman`/`SHELLDLL_DefView`/`WorkerW`), physical monitors, GPU drivers, and external local media/DLLs.

Execute these commands from a normal Windows PowerShell terminal in the repository root and record Pass/Fail.

---

## Test Environment Metadata (Fill Per Run)
- **Windows Version & Build**: `Windows 11 Pro 10.0.26200 (Build 26200)` (auto-detected)
- **GPUs**: `AMD Radeon 780M Graphics` (iGPU) + `NVIDIA GeForce RTX 4070 Laptop GPU` (dGPU)
- **Monitor Topology** (count, resolutions, DPI scales, arrangement): _Fill on run_
- **LGPL `libmpv-2.dll` Source & Build Date**: _Fill on run_

---

## Phase 1: `desktop-host` MVP (Behind-Icons Window + Animated Color)

### Commands to Run
```powershell
# 1. Inspect your live Windows 11 24H2 Progman/SHELLDLL_DefView/WorkerW hierarchy
cargo run -p frame-tools -- probe-desktop

# 2. Quick 3-second GDI behind-icons smoke test
cargo run -p frame-tools -- test-gdi-embed --seconds 3

# 3. Phase 1 full multi-monitor animated color wallpaper (default: DX12 DirectComposition, LowPower iGPU, 30 FPS)
cargo run --release -p frame-tools -- run-color --fps 30

# If icons disappear or canvas does not appear on live 24H2 Progman, test fallback combinations:
cargo run --release -p frame-tools -- run-color --child-style layered --presentation visual
cargo run --release -p frame-tools -- run-color --child-style layered --presentation hwnd
```

### Checklist
- [ ] **`probe-desktop` hierarchy**: Reports `Selected embedding mode: RaisedDesktopProgmanChild` (on Win 11 24H2+) and lists all connected monitors with exact physical pixel bounds and DPI %.
- [ ] **Z-Order behind icons**: Desktop icons are rendered clearly **in front of** the animated aurora gradient and remain clickable/draggable.
- [ ] **Hidden desktop icons toggle**: Right-click Desktop -> View -> uncheck "Show desktop icons" and re-check it; confirm whether wallpaper remains visible or note behavior.
- [ ] **Windows 11 24H2 shell integrity**: `Win+D` (Show Desktop), `Alt+Tab`, Task View (`Win+Tab`), Start Menu, and Taskbar behave normally; wallpaper does not minimize on `Win+D` and does not appear in `Alt+Tab` or Taskbar.
- [ ] **Multi-monitor placement**: One window spawns per monitor covering exact bounds with no 1-pixel gaps or off-by-origin shift (including monitors placed left/above primary).
- [ ] **Mixed DPI scaling**: Monitors with different DPI scales render crisp full-coverage gradients.
- [ ] **Monitor hotplug & display change**: Plugging/unplugging a monitor or changing resolution/DPI updates wallpaper windows cleanly without crashing.
- [ ] **Explorer restart recovery**: Restarting `explorer.exe` via Task Manager triggers `TaskbarCreated` re-attachment behind desktop icons cleanly.
- [ ] **Clean exit restoration (`Ctrl-C`)**: Pressing `Ctrl-C` exits cleanly and leaves the stock Windows desktop wallpaper intact with no frozen residual frame.
- [ ] **Mouse cursor reactivity**: Moving the mouse across empty desktop space moves the subtle glow under the cursor while desktop icon clicks, marquee selection, and right-click context menu continue working normally.
- [ ] **Fullscreen pause**: Launching a borderless or exclusive fullscreen game/app (or YouTube fullscreen) pauses rendering on that monitor (Task Manager GPU % drops to ~0%); leaving fullscreen resumes smoothly.
- [ ] **Battery saver / Lock screen (`Win+L`)**: Enabling Battery Saver or locking the session pauses rendering; disabling/unlocking resumes.
- [ ] **GPU & CPU efficiency check**: In Task Manager -> Performance, verify **RTX 4070 stays at 0% (asleep)** while `AMD Radeon 780M` handles rendering at minimal % and `frame-tools.exe` CPU % stays near `0.0–0.5%` (and `0.0%` while paused).

---

## Phase 2: Video Wallpaper (`frame-video`)

### Required External Files (Gitignored — Do Not Commit)
1. **LGPL-2.1 `libmpv` DLL**: Place an LGPL-only Windows x64 `libmpv-2.dll` (or `mpv-2.dll`) at:
   `third_party\mpv\libmpv-2.dll`
2. **Sample Video Wallpaper Fixture**: Place a short 5–10s looping `.mp4` or `.webm` + minimal `project.json` at:
   `tests\fixtures\video\sample_video\`
   (or pass any local `.mp4` path directly!)

### Commands to Run
```powershell
# 1. Benchmark all 4 D3D11/zero-copy/child-style combinations on synthetic 24H2 harness
cargo run --release -p frame-tools -- bench-video tests/fixtures/video/sample_video --seconds 4

# 2. Run video wallpaper live behind desktop icons (accepts either folder with project.json or direct .mp4/.webm)
cargo run --release -p frame-tools -- run-video tests/fixtures/video/sample_video --scale fill

# Optional fallback if live 24H2 Progman + mpv wid needs layered child style:
cargo run --release -p frame-tools -- run-video tests/fixtures/video/sample_video --scale fill --child-style layered

# Optional test with audio enabled and iGPU pinning:
cargo run --release -p frame-tools -- run-video tests/fixtures/video/sample_video --unmute --volume 30 --adapter "AMD Radeon 780M Graphics"
```

### Checklist
- [ ] **`bench-video` output**: Confirms `hwdec=Some("d3d11va")` and `vo=Some("gpu-next")` with `dropped=Some(0)` and no green edge lines on `gpu-next-zero-copy` (note if `gpu-next-copy` is cleaner).
- [ ] **Hardware decode efficiency**: Task Manager shows active **Video Decode** engine on iGPU, RTX 4070 stays idle (`0%`), CPU usage is minimal (`<1%`), and RAM is lower than Wallpaper Engine playing the same video.
- [ ] **Z-order behind desktop icons**: Video plays smoothly behind clickable desktop icons; `Ctrl-C` cleanly restores the desktop.
- [ ] **Seamless looping**: No black flash or stutter when the video loops back to 0:00.
- [ ] **Scaling modes**: Verify `--scale fill`, `--scale fit`, `--scale stretch`, and `--scale center` behave as expected.
- [ ] **Audio & fullscreen pause**: `--unmute` plays audio; launching a fullscreen app pauses BOTH video decoding and audio (`0%` GPU/Video Decode); exiting fullscreen resumes seamlessly.
- [ ] **Multi-monitor playback**: Video runs cleanly on all connected monitors with independent per-monitor fullscreen pause.

---

## Phase 3: Web Wallpaper (`frame-web` — WebView2 + WE JS API)

### Required Local Fixture (Gitignored — Do Not Commit)
Place a Wallpaper Engine web wallpaper folder (containing `project.json` + `index.html` and assets) at:
`tests\fixtures\web\<wallpaper_folder>\`

### Commands to Run
```powershell
# 1. Self-contained WebView2 + WE JS API round-trip check (no fixtures needed)
cargo run -p frame-tools -- test-web-shim --seconds 3

# 2. Run a real Wallpaper Engine web wallpaper behind desktop icons
cargo run --release -p frame-tools -- run-web tests/fixtures/web/<wallpaper_folder>

# Optional: test with DevTools or alternate 24H2 child style
cargo run --release -p frame-tools -- run-web tests/fixtures/web/<wallpaper_folder> --devtools
cargo run --release -p frame-tools -- run-web tests/fixtures/web/<wallpaper_folder> --child-style dcomp
```

### Checklist
- [ ] **Z-order behind icons**: Web wallpaper renders smoothly **behind** clickable Windows desktop icons with no white startup flash (`background_color = black`).
- [ ] **Assets & scripts load cleanly**: Relative JS/CSS/WebGL/image/audio assets load over `https://frame.localhost/` with zero CORS errors (verify with `--devtools` Console if anything looks off).
- [ ] **WE `wallpaperPropertyListener`**: Initial defaults from `project.json` are delivered via `applyUserProperties` + `applyGeneralProperties({ fps })` and reflected visually.
- [ ] **Mouse interaction behind icons**: Moving the mouse across empty desktop space triggers hover/parallax effects in the web wallpaper while desktop icons & right-click menu remain unbroken.
- [ ] **Fullscreen & Battery Saver pause**: Launching a fullscreen app hides/pauses WebView2 (`setPaused(true)` + visibility off) and drops CPU/GPU usage near `0%`; leaving fullscreen resumes smoothly.
- [ ] **Multi-monitor & clean exit (`Ctrl-C`)**: Spawns on all monitors, handles display resize, and restores the Windows desktop cleanly on `Ctrl-C`.

---

## Phase 4a: Scene `.pkg` / `.tex` / `scene.json` Verification

### Required Local Fixture (Gitignored — Do Not Commit)
Place a Wallpaper Engine scene wallpaper folder (containing `project.json` + `scene.pkg` or `scene.json`) at:
`tests\fixtures\scene\<wallpaper_folder>\`

### Commands to Run
```powershell
cargo run -p frame-tools -- pkg-extract tests/fixtures/scene/<wallpaper_folder>/scene.pkg tests/output/extracted
cargo run -p frame-tools -- tex-to-png tests/fixtures/scene/<wallpaper_folder>/scene.pkg tests/output/pngs
cargo run -p frame-tools -- scene-dump tests/fixtures/scene/<wallpaper_folder>
```
Verify all PNGs in `tests/output/pngs` open cleanly with correct orientation/transparency, and note any reported unsupported `.tex` format IDs or unknown JSON fields so we can add support next.

---

## Phase 4b / 4c: Animated Scene Effects, Maximize-Pause & Visual Parity Verification

### Commands to Run (PowerShell — no angle brackets)
```powershell
# 1. Run animated scene wallpapers LIVE behind your desktop icons (Ctrl-C to exit)
#    (java_programming: 5-pass animated shine light rays)
cargo run --release -p frame-tools -- run-scene tests/fixtures/scene/java_programming --fps 30

#    (minimalist_clock: undulating topographic waves via foliagesway)
cargo run --release -p frame-tools -- run-scene tests/fixtures/scene/minimalist_clock --fps 30

#    (Lofi Rainy Cabin: 5 layers + 27/27 live effects — swaying plants, fire, smoke, pulsing lamps)
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30

#    (Enchanted Forest: masked animated waterripple on the lake)
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\3020594952" --fps 30

# 2. (Optional) Compare two real PNG files (replace ref.png with your Wallpaper Engine screenshot path)
cargo run --release -p frame-tools -- compare ref.png tests/output/s3_java_t0.png --diff-out tests/output/java_diff.png
```

### Checklist
- [x] **Live animation**: `java_programming` shows shimmering shine rays, `minimalist_clock` shows moving topographic waves, and `3020594952` shows rippling lake water (verified by owner).
- [x] **Maximize pause -> 0% GPU**: Maximizing Task Manager drops `frame-tools.exe` GPU usage to `0%` (verified by owner).
- [x] **Z-order & efficiency**: Renders behind clickable desktop icons on **iGPU** (verified by owner).

---

## Phase 4d — Particle Systems (Stage S4) & `.mdl` Puppet Mesh / Skeletal Animation (Stage S5)

Run these commands from the repository root in Windows PowerShell to verify particles and animated puppets live behind your desktop icons (`Ctrl-C` to exit each test):

```powershell
# 1. Stray Feline (3085606089): 21-bone .mdl puppet + blinking/breathing/ears/head-sway + whisker sway + rain particles
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\3085606089" --fps 30

# 2. Lofi Rainy Cabin (2447397404): 27 animated effects + diagonal rain behind window frame + falling autumn leaves
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30

# 3. 11-Particle Forest (1959836574): golden light shafts, drifting mist/fog, glowing fireflies, tumbling leaves, sparkles
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\1959836574" --fps 30
```

### Checklist
- [ ] **Stray Feline (`3085606089`) puppet assembly & motion**: The cat renders cleanly as one assembled character (ears, eyelids, eyes, whiskers in their proper positions — zero broken/detached atlas fragments). Watch for ~5 seconds to confirm smooth eye blinking, ear twitches, chest breathing, subtle head sway, swaying whiskers, and falling rain.
- [ ] **Lofi Cabin (`2447397404`) particles & z-order**: Rain falls diagonally **behind** the cabin window frame (`Vordergrund`) and **in front of** the distant mountains, autumn leaves drift past, plants sway, and fire flickers.
- [ ] **11-Particle Forest (`1959836574`)**: Soft white/golden light shafts and drifting fog render smoothly (no solid red boxes), green fireflies drift, and autumn leaves tumble cleanly.
- [ ] **Efficiency & pause**: All three run smoothly on iGPU (`AMD Radeon 780M`), dGPU stays `0%`, and maximizing any window drops GPU usage to `0%`.

---

## Phase 4e — WASAPI Loopback Audio FFT (`frame-audio`), SceneScript (`frame-script`), `Text` Layers & Parity Fixes

Run these commands from the repository root in Windows PowerShell (`Ctrl-C` to exit live desktop tests):

```powershell
# 1. Test live Windows WASAPI loopback audio spectrum (play music or YouTube while running!)
cargo run --release -p frame-tools -- probe-audio --seconds 5

# 2. Lofi Rainy Cabin (2447397404): Live local-time pixel clock on the upper-right window pane + 27 effects + rain & leaves
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30

# 3. Stray Feline (3085606089): 9/9 effects (including live WASAPI Simple_Audio_Bars!), faster natural rain, cat puppet + Head sway SceneScript
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\3085606089" --fps 30

# 4. 11-Particle Forest (1959836574): Parity-fixed natural teal tone, subtle mist, small tumbling leaves, pinpoint fireflies (0 audio/script overhead)
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\1959836574" --fps 30
```

### Checklist
- [ ] **`probe-audio` live spectrum**: With silence it reports `silent=true`; while playing music/YouTube, `peak` and left/right bass/mid/treble bars react smoothly in real time without needing any microphone permission.
- [ ] **Lofi Cabin (`2447397404`) live clock**: The tilted retro pixel-art clock (`HH:MM`, matching your current Windows system time) renders cleanly on the upper-right cabin window pane and updates automatically when the minute ticks over.
- [ ] **Stray Feline (`3085606089`) parity & audio**: Rain streaks fall quickly and naturally (no slow over-stretched streaks), cat head sway & blinking run smoothly, and audio-reactive bars respond when music is playing (and stay cleanly out of the way when silent).
- [ ] **Forest (`1959836574`) parity**: Original deep teal tones, subtle mist/fog, small crisp leaves, and delicate pinpoint fireflies on the right match Wallpaper Engine closely.
- [ ] **Efficiency & pause**: CPU/GPU stays low on iGPU (`AMD Radeon 780M`), dGPU stays `0%`, non-audio scenes (`2447397404`, `1959836574`) do not open WASAPI loopback, and maximizing any window drops GPU usage to `0%`.

---

## Phase 4f — Windows SMTC Media Integration, Scene Sound (`rodio`), Scripted Effect Uniforms, Lights & 3D Camera

Run these commands from the repository root in Windows PowerShell (`Ctrl-C` to exit live desktop tests):

```powershell
# 1. Lofi Rainy Cabin (2447397404): Live ambient Lofi MP3 soundtrack (rodio) + live clock + 27 effects + rain & leaves
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30

# 1b. Same scene with custom volume (35%) or completely muted:
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30 --volume 35
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\2447397404" --fps 30 --mute

# 2. Stray Feline (3085606089): Live Windows SMTC song Title + Artist display + audio bars + direct-swapchain final pass!
#    Start playing a song on Spotify, YouTube (Chrome/Edge), or any Windows media player while running!
cargo run --release -p frame-tools -- run-scene "C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\3085606089" --fps 30
```

### Checklist
- [ ] **Lofi Cabin (`2447397404`) ambient sound & auto-pause**: The embedded Lofi MP3 track plays smoothly at default volume, respects `--volume 35` and `--mute`, pauses automatically when you maximize any window (and resumes cleanly when you unmaximize), and stops immediately on `Ctrl-C`.
- [ ] **Stray Feline (`3085606089`) Windows SMTC media metadata**: When playing a track in Spotify / Chrome / Edge / Media Player, the scene's `Artist Name` and `Media Title` text layers update automatically with the live song info and hide/fade cleanly when paused or stopped; `Simple_Audio_Bars` opacity script reacts smoothly to live audio.
- [ ] **No stutter / low GPU & RAM**: Confirm `frame-tools.exe` stays well below real Wallpaper Engine in both RAM and GPU on iGPU, and dragging windows across the desktop never causes stutter or false pausing.

---

## Phase 5 — Application Wallpapers, System Tray, Library Discovery, Persistent Config & Visual Polish

Run these commands from the repository root in Windows PowerShell:

```powershell
# 1. List all discovered Steam Workshop & local WE wallpapers in your library:
cargo run --release -p frame-tools -- list-library

# 2. Launch Stray Feline by Workshop ID (now with white Solid baseline under audio bars + warm golden bloom + System Tray icon!) and save as default:
cargo run --release -p frame-tools -- run-wallpaper 3085606089 --fps 30 --save

# 3. Relaunch with ZERO arguments (automatically resumes your saved wallpaper from %APPDATA%\frame-rust\settings.json!):
cargo run --release -p frame-tools -- run-wallpaper

# 4. Inspect your saved configuration:
cargo run --release -p frame-tools -- show-config

# 5. Test Application wallpaper embedding behind desktop icons (e.g. Windows Character Map or any standalone .exe):
cargo run --release -p frame-tools -- run-app C:\Windows\System32\charmap.exe
```

### Checklist
- [x] **Stray Feline (`3085606089`) baseline & glow**: Verified by owner.
- [x] **System Tray icon**: Verified by owner.
- [x] **Persistent config (`--save`)**: Verified by owner.
- [x] **Application wallpaper (`run-app`)**: Verified by owner.

---

## Phase 6 — Desktop Manager GUI (`frame-ui`) & General Particle Perspective Fix

Build both `frame-tools` (background worker) and `frame-ui` (desktop manager) in release mode, then launch `frame-ui`:

```powershell
# 1. Build both release binaries (required once so frame-ui finds target\release\frame-tools.exe):
cargo build --release -p frame-tools -p frame-ui

# 2. Launch the full desktop GUI (auto-resumes your saved wallpaper, opens the library window + tray icon):
.\target\release\frame-ui.exe

# Optional: start minimized directly into the system tray (0 MB UI RAM):
.\target\release\frame-ui.exe --minimized
```

### Checklist
- [ ] **Visual Craft & Library Grid**: Window opens with dark native Windows titlebar, matte graphite Wallpaper Engine–style layout (zero AI-slop aesthetics), animated `.gif` thumbnails for your 33 Steam Workshop & preset wallpapers, instant search (`/`), type filters (`All / Scene / Video / Web / App`), `Audio` filter, and sorting.
- [ ] **Switching & Applying Wallpapers**: Double-click any wallpaper (or click a tile -> **Apply Wallpaper**) to switch cleanly between Scene (`3085606089`, `2447397404`, `1959836574`), Video (`1498197700`), and Web (`1373816444`) wallpapers with zero GPU/RAM leaks.
- [ ] **Dynamic Property Editor**: Select `Stray Feline` (`3085606089`) or `Lofi Cabin` (`2447397404`), tweak a slider/toggle/color in the right-hand **Properties** panel, click **Apply Properties**, and confirm the live wallpaper updates immediately (and **Reset Defaults** restores defaults).
- [ ] **General Particle Perspective Fix (`3085606089`)**: Verify rain streaks now show natural 3D depth separation (fast close-up foreground streaks + distant fine drizzle) matching WE's `perspectiveoverridefov: 95°`.
- [ ] **Displays & Settings Tabs**: Check **Displays** shows your real monitor resolution/DPI topology; check **Settings** saves FPS (`15/30/60/120`), Master Volume, GPU profile, and Pause rules atomically and applies them live.
- [ ] **Close-to-Tray 0 MB UI RAM & Clean Exit**: Click the window's `X` close button -> the UI closes cleanly to the system tray while your wallpaper keeps running (check Task Manager: WebView2 UI memory disappears!). Double-click the tray icon (or right-click -> **Open frame-rust**) to reopen instantaneously; right-click tray -> **Exit frame-rust** to stop everything cleanly with zero leftover processes.

---

## Phase 7 — Single-Row WE Tab Deck, Filter Results Drawer, Per-Monitor Workers, Playlist Auto-Cycle & 3D `.mdl` Scenes

> Note: Close any running `frame-ui.exe` (tray right-click -> **Exit frame-rust**) before rebuilding `--release`.

```powershell
# 1. Rebuild release binaries with all Phase 7 features:
cargo build --release -p frame-tools -p frame-ui

# 2. Launch frame-ui:
.\target\release\frame-ui.exe
```

### Checklist
- [ ] **Single-Row Header (No Duplicate Logo)**: Verify there is only the native Windows titlebar copper-`F` logo + `"frame-rust 0.1.0"`, directly followed by the single-row WE folder-tab deck (`Installed / Discover / Favorites` | live pill + transport | `Import / Displays / Settings`).
- [ ] **Collapsible "Filter Results" Drawer**: Click **Filter Results** on both **Installed** and **Discover** tabs -> verify `Reset Filters`, `Show only` (`Approved / Audio Responsive / Customizable`), collapsible `Type`, `Age Rating`, `Resolution`, `Genre` checkboxes with `All / None`, and the `(Filtered)` badge work smoothly.
- [ ] **3D `.mdl` Depth-Buffered Scene (`3477054430` — *Cat with headphones on the roof*)**: Double-click *Cat with headphones on the roof* in **Installed** -> verify the 3D cat with pink headphones, rooftop, glowing city windows, and starry sky render cleanly with proper depth occlusion, and moving the mouse across the desktop smoothly turns the cat's head to follow the cursor! Also try WE 3D presets (`Demon Core`, `Neon Sunset`).
- [ ] **Per-Monitor Independent Wallpapers**: In **Displays**, select a specific monitor and apply a different wallpaper to each monitor (or test CLI `.\target\release\frame-tools.exe run-wallpaper 3477054430 --monitor \\.\DISPLAY1`).
- [ ] **Playlist Auto-Cycle**: In **Settings**, set **Playlist Auto-Cycle** to `5 min` (optional `Favorites only` + `Shuffle`) and verify wallpapers rotate automatically.
- [ ] **Shuffle in rounds**: with **Shuffle order** on and a playlist of 5, press **Next Wallpaper** 5 times, with a restart in between: no wallpaper comes twice.

---

## Phase 8 — 6 Wallpaper Parity Fixes, Per-Wallpaper Audio Controls, Cropped `F` Tray Icon & Dark Popup Menu

```powershell
# Launch the freshly built stripped thin-LTO release GUI:
.\target\release\frame-ui.exe
```

### Checklist
- [ ] **Per-Wallpaper Audio Mute & Volume in Properties**: Select a wallpaper with music (e.g. `3388716953` *sims cat vibing on train* or `2447397404` *Lofi Cabin*), toggle **Wallpaper Audio** OFF in the right-hand **Properties** panel -> music stops immediately while other wallpapers stay unaffected; adjust the **Volume** slider and confirm it persists across switches.
- [ ] **Cropped Copper-`F` Tray Icon + Left-Click Dark Menu**: Look at the bottom-right Windows system tray -> verify the bold copper-`F` icon is sharp and unmistakable. **Left-click** (and right-click) the tray icon -> verify the matte-dark (`#15181d`) custom popup menu opens with bold `Open frame-rust`, copper active dots for `Pause`/`Mute`, and soft-crimson hover on `Exit frame-rust`.
- [ ] **All 6 Fixed Wallpapers**:
  - `3388716953` (*sims cat vibing on train*): stays fullscreen & animated (no tiling grid!).
  - `Neon Sunset`: starry deep-blue sky with cyan horizon glow, pinpoint stars, striped sun, neon mountains (no white sky!).
  - `Fantastic Car`: loads cleanly with zero worker error, solid glossy red Mustang + racing stripes + glass interior!
  - `Shimmering Particles`: warm golden round bokeh orbs (not B&W, not vertically stretched!).
  - `Demon Core`: fiery red/orange spiky 3D core & diamond nebula (not grayscale!).
  - `Dino Run`: crisp animated pixel dinosaur running smoothly on grass with moon & mountains!

---

## Phase 8b — Universal 3D Camera Rotation, Interactive Desktop Clicks (`Dino Run`) & Hide Anime Filter

```powershell
.\target\release\frame-ui.exe
```

### Checklist
- [ ] **Universal 3D Camera Angle (`3477054430` — *Cat with headphones on the roof*)**: Open `3477054430` and confirm the framing matches real Wallpaper Engine 1:1 (cat + glowing Moon positioned on the right third at `X ≈ 80%`, glowing apartment blocks and diagonal red roof on the left).
- [ ] **Interactive `Dino Run` Jump + Properties**: Open `Dino Run`, **left-click anywhere on your empty desktop** -> verify the pixel dinosaur immediately switches to its jump pose and leaps cleanly into the air (and lands back smoothly), follows your cursor horizontally, and switching **Dino** (`Vita / Doux / Mort / Tard`) or **Level** (`Mountains / Glacier / Country / Industrial / Mario`) in **Properties** switches the live character and background!
- [ ] **Hide Anime Filter (`Installed` & `Discover`)**: Open **Filter Results** on **Installed** -> tick **Hide Anime** -> anime-tagged wallpapers disappear immediately; open **Discover** -> tick **Hide Anime** -> Steam Workshop refreshes with `&excludedtags[]=Anime` so zero anime wallpapers appear in search/trending results.

---

## First-Run Onboarding Wizard, Quality Engine & Multi-Source Free Discover

```powershell
# Launch UI (rebuild release if testing release binaries):
cargo build --release -p frame-tools -p frame-ui
.\target\release\frame-ui.exe
```

### Checklist
- [ ] **First-Run Setup Wizard**: Opens automatically on first launch (or via **Settings → Run Setup Wizard**). Verify Step 1 (Low/Medium/High/Ultra presets + 15/24/30/60 FPS pills), Step 2 (Pause & Startup toggles), Step 3 (Library & Steam WE detection summary), and that choices persist into `settings.json`.
- [ ] **Quality Settings (End-to-End)**: In **Settings → Graphics Quality & Performance**, switch presets (`Low / Medium / High / Ultra`) and individual knobs (`Render resolution 50/75/100%`, `Particle density 50/75/100%`, `Bloom`, `3D shadows`, `Reflections`, `SSAO`), click **Save & Apply**, and confirm the active Scene wallpaper reloads cleanly with lower/higher GPU footprint.
- [ ] **Steam Workshop InfoBar**: Open **Discover → Steam Workshop** and verify the first-visit Windows 11 InfoBar clearly explains how Steam Workshop + original Wallpaper Engine ownership work, dismisses permanently via **Got it**, and re-opens via `?`.
- [ ] **Keyless Free Discover Sources**: Test **Wallhaven (4K)** (search, sort, 4K+ filter, Hide Anime), **NASA Live** (Public Domain space timelapses), **Wikimedia Loops** (CC0 / Public Domain / CC-BY videos), and **Free Catalog**; click **Download & Apply** on an item and verify it downloads into `%LOCALAPPDATA%\frame-rust\downloads\`, appears in **Installed**, and plays on the desktop.

---

## v2.0.0 Pre-Release Readiness Checklist

```powershell
# Close any running frame-ui.exe from the system tray first, then build & run release:
cargo build --release -p frame-tools -p frame-ui
.\target\release\frame-ui.exe
```

### Checklist
- [ ] **Zero-Flash Wallpaper Switching & Reloading**: Switch rapidly between two heavy Scene wallpapers (e.g. `3085606089` and `1959836574`) and change a property -> **Apply Changes**. Verify the previous wallpaper stays visible until frame 1 of the new wallpaper is painted (no 3–4s bare Windows desktop flash).
- [ ] **Settings 4-Tab Sub-Navigation**: Open **Settings** and verify all 4 tabs (`Quality & Performance`, `Playback & Rules`, `Playlists & Hotkeys`, `Library & System`) switch cleanly with no cramped or clipped controls even on narrower windows.
- [ ] **Per-Application Rules**: In **Settings → Playback & Rules**, click quick-add `chrome.exe · Keep Running` (or add `notepad.exe · Pause` / `vlc.exe · Mute`). Verify maximizing Chrome keeps the wallpaper running, focusing a `Pause` app pauses rendering, and focusing a `Mute` app silences wallpaper audio.
- [ ] **Mute on Other App Audio**: Enable **Mute when another app plays audio**, play a wallpaper with music (e.g. `2447397404` or `3388716953`), then start a YouTube video or Spotify track -> verify wallpaper audio mutes automatically within ~1s and resumes when the other audio stops.
- [ ] **Laptop Battery Pause**: Unplug AC power with **Pause on laptop battery power** enabled -> verify wallpaper pauses cleanly even when Windows Battery Saver is OFF.
- [ ] **Per-Wallpaper Alignment & Playback Speed**: Select a Scene or Video wallpaper -> adjust **Alignment** (`Cover / Contain / Stretch / Center`) and **Playback Speed** (`0.50×` / `1.50×`) in the right-hand Inspector -> confirm framing and animation/video speed update immediately and persist.
- [ ] **Multi-Monitor Mode Selector**: Open **Displays** and test `Per Display`, `Clone`, and `Span All` (if 2+ displays are connected, verify `Span All` stretches one seamless canvas across all monitors).
- [ ] **Named Custom Playlists & Global Hotkeys**: Create a playlist in **Settings → Playlists & Hotkeys**, right-click 2–3 wallpapers to add them, close the UI window to the system tray, and press **`Ctrl+Alt+P`** (Pause/Resume), **`Ctrl+Alt+M`** (Mute/Unmute), and **`Ctrl+Alt+N`** (Next Wallpaper) — plus test **Next Wallpaper** in the dark tray popup menu.
- [ ] **Drag & Drop Import**: Drag a local `.mp4`, `.jpg`, or wallpaper project folder from File Explorer onto the `frame-rust` window -> verify the dashed Fluent drop overlay appears and dropping imports it into **Installed**.
- [ ] **Safe Disk Delete**: Right-click a downloaded Wallhaven/NASA/Wikimedia/Free Catalog wallpaper -> click **Delete from Disk** -> confirm it deletes cleanly (and verify Steam Workshop / WE Preset items never show **Delete from Disk**).
- [ ] **Systemic Fixes Verification (`3293156956` & `884307090`)**:
  - `3293156956` (*Moonlight*): confirm radial cyan light shafts stream softly from the moon (`Light shafts - radial`, `"shape": "quad"`), with zero giant squares even if tested with WE `assets/` disabled.
  - `884307090` (*Perfect Wallpaper*): confirm background image, clock, and sakura WebGL petals render cleanly on first load (no `file:///null` / broken slideshow) and Task Manager shows low WebView2 + `dwm.exe` GPU% (throttled to your configured FPS and dropping to ~0% when paused).

## Web wallpaper clicks (#111, #112)

- [ ] Koi pond or any canvas wallpaper: clicking open water reacts.
- [ ] A wallpaper with its own settings button: the button opens the panel, its buttons and checkboxes work, its sliders drag.
- [ ] Clicking next to a button does not press it.
- [ ] Dragging a selection box around desktop icons still works over an interactive wallpaper.

## Scene sounds and video GPU (#115, #114)

- [ ] `2725249413`: exactly one background track plays (which one depends on the time of day).
- [ ] `3353695150`: one song plays; its buttons switch tracks without the old one going on.
- [ ] A scene with plain looping ambient sounds (`3846170330`) sounds as before.
- [ ] Mute and unmute, and a fullscreen pause, leave the same track playing.
- [ ] On a two-GPU PC, a video wallpaper uses the GPU chosen in Settings (Task Manager, per-process GPU column).

## Frame pacing, new look and requests (#92, #113, #118, #120)

- [ ] A scene with slow particles or fog (`1960765686`) and a Live2D model move evenly, without hitches.
- [ ] Inspector buttons stay inside the panel in every language; the playing card shows an accent line and caption.
- [ ] Download something from Discover: the bottom right shows speed and total, and the panel has values.
- [ ] Reset the network monitor with no stream running. Simulate a Discover download reporting 0, 65536 and 131072 bytes within 200 ms, then finish it. **Session Total** should still show `128 KB`.
- [ ] Now Playing tab: every option changes the preview; Apply shows the same layout on the desktop.
- [ ] Your own music: choose a file for a video, an image, a scene and a web wallpaper. It loops, replaces the wallpaper's sound, stops on mute and on a fullscreen pause, and Remove brings the old sound back.
- [ ] Tray, with a playlist that has wallpapers: Next Playlist goes through the lists and back to all wallpapers.
- [ ] Hide desktop icons (1 minute): they disappear when idle and return at the first mouse move. End `frame-rust` from Task Manager while they are hidden: they return. With "Show desktop icons" off in Explorer they never appear.
- [ ] Apply a wallpaper (also the Music one), press Stop, quit from the tray and start again: nothing plays. Apply one: it is back after the next restart. With a playlist timer set, Stop stays stopped.

## Single-decode Clone mode (#85)

Needs two displays of the same aspect ratio.

- [ ] Display mode Clone, Settings → "Clone: decode video once" on: both displays show the video.
- [ ] Task Manager shows one video decode load, not two.
- [ ] A fullscreen app on one display leaves the video running; on both displays it pauses.
- [ ] Unplug and replug a display, then change a resolution: the picture returns on both.
- [ ] Switch wallpapers ten times: no black screen, no freeze.
- [ ] Turn the setting off: playback is as before.

## Scaled video (#126)

- [ ] A 4K video on a 1080p or 1440p display looks as sharp as before; the worker log says `video processor scaling`.
- [ ] A 1080p video on a 1080p display is left alone.
- [ ] HDR and 10 bit videos keep their colours.
- [ ] Portrait display, and each scale mode (fill, fit, stretch, center).
- [ ] Switching wallpapers is as quick as before, with no black flash.
- [ ] Move the wallpaper to a larger display: it turns sharp again.

## Scene memory: shared pipelines and fonts

- [ ] Clocks and dates in scenes show every character, also CJK ones and symbols such as a moon, and keep doing so when the day changes.
- [ ] Scenes with the same effect on many layers look as before.
- [ ] Sounds in scenes play, loop and change tracks as before.

## YouTube, picture position and folders

- [ ] With an old yt-dlp the YouTube tab warns, and a stream that cannot play ends with a message; the previous wallpaper stays.
- [ ] With a current yt-dlp a stream starts, and keeps playing past ten minutes.
- [ ] Cover on a display of another shape: the position sliders move video, picture and scene wallpapers; the middle looks as before.
- [ ] Folders: create from a card's menu and from the bar, rename, delete; they are still there after a restart.
- [ ] `2370927443`: the track card sits on the chalkboard, the window panes are clear with fine drops.
- [ ] `3414858021` and `3410266156`: the whole picture shows, with the clock in the bottom right corner.
- [ ] Update from the first release with the new updater to the next one: the app closes, the installer shows its progress bar and the app comes back.
- [ ] Two monitors, the setting "decode a video once" on: an all-displays video and a YouTube stream show on both, pause when both are covered, and survive unplugging one.
- [ ] A video set to stop after 10 s stays on its last picture, survives a fullscreen app and monitor sleep, and `Ctrl+Alt+R` plays it again.
- [ ] "Free GPU memory when paused" and "Create wallpaper cache" both on: minimize a maximized window and the last picture shows at once, then the scene goes on (`#172`, not checked on screen yet).
- [ ] Right-click the desktop while a heavy scene loads; the menu opens at once (`#168`).
- [ ] A web wallpaper with sound and "mute when another app plays audio" keeps playing (`#157`).
- [ ] `3597772384`: the two moons beside the day name are drawn; a large drop on the glass shows the view upside down (compare with Wallpaper Engine).
- [ ] With a release newer than the running build and the window closed, one Windows notification appears; clicking it opens the window (`#165`).
- [ ] On a machine with an old graphics driver the window says so, videos still play and no "entry point not found" box appears (`#167`).
- [ ] With a maximized window, `worker-last.log` names it in a "paused on" line (`#155`).
- [ ] `3597772384` left running for 30 minutes: the worker's memory in Task Manager stays where it was after the first minute (`#156`).
- [ ] A web wallpaper with a long settings panel: the wheel scrolls it while the pointer is over the desktop, and does nothing while over another window (`#111`).

## Smooth transition (#181)

- [ ] Switch between a video, a scene and a web wallpaper: each dissolves into the next, with no flash of the Windows wallpaper.
- [ ] With two monitors, apply to all displays and to one: only the changed monitors fade.
- [ ] Turn Settings → Smooth transition off: wallpapers cut as before.

## Parallax, effect opacity and blend modes

- [ ] Scene 3414858021: the neck and collar are drawn, the date is on one line with the credit under the weekday, and a dark shadow lies beside the raised finger.
- [ ] Move the mouse over a parallax scene: the layers follow without showing edges.

## Energy Saver (#223)

- [ ] With Energy saver on in Quick Settings and default settings, wallpapers keep playing.
- [ ] Turn on "Pause while Energy Saver is on": the wallpaper stops within a second; switching Energy saver off resumes it.

## Music background (#219)

- [ ] Music tab: choose a picture, move blur, brightness and opacity; the wallpaper follows each change. Choosing a backdrop style removes the picture.
- [ ] With two displays in per-display mode, apply Music to one of them only; Stop leaves other wallpapers running.

## Explorer restart

- [ ] With a scene, then a video wallpaper running, restart Windows Explorer from Task Manager: the wallpaper is back and moving within a few seconds, without applying it again.

## Zoom

- [ ] On a video, set Zoom to 200%: the picture is closer and the position sliders move it to each edge. At 100% it looks as before.
- [ ] The same on a scene; clicks on its buttons still land where the buttons are.

## Proxy, library view, start change and shortcuts (#272, #248, #260, #275)

- [ ] Settings, Library: with a proxy `http://host:port`, a YouTube video is added and plays; an address without `http://` is refused with a message.
- [ ] Change sort, thumbnail size, folder and filters, close to the tray and open again: all are as left.
- [ ] Filter Results, "With Sound": wallpapers with sound of their own or added music stay; a video whose sound track has nothing on it goes. Still on after a restart.
- [ ] Filter Results, "Resolution": only wallpapers of the ticked groups stay, web pages under "No fixed resolution". Sort by "Size on disk": the largest is first and each shows its size. Both are as left after a restart.
- [ ] Settings, Library, "Hide the wallpapers that come with Wallpaper Engine": they leave the library at once, one that plays goes on, and "Next Wallpaper" no longer chooses them. Off: they are back.
- [ ] Settings, Library, "Favorites from Steam": with the link to a public profile, Import adds its favorites that are in the library and says how many are not; pressed again it adds none. A private profile, a wrong link and no network each give their own message, and no favorite is ever removed.
- [ ] Ctrl+click and Shift+click pick several wallpapers; the right-click menu adds them to a folder and a playlist, and Escape unpicks.
- [ ] Playlists: "Change when frame-rust starts" on, quit and start: another wallpaper shows, and nothing changes after "Stop".
- [ ] Playlists, OLED care: turn it on with rotation off and set `maxMinutes` of `oledCare` in `settings.json` to 5: each display that is on changes after five minutes, also when the app was restarted in between; one that is off, or whose playlist is Off, keeps its wallpaper.
- [ ] Settings, Hotkeys: add shortcuts for two playlists on one display and "next" on all; each works with the app in the tray, `Ctrl+C` is refused.

## Widgets (Windows)
- [ ] Widgets tab: the picture is your desktop, with the wallpaper that runs. The Library switch opens the library; a click adds, Desktop shows it on the picture and on the desktop.
- [ ] The picture is sharp, and follows within a few seconds when another wallpaper is applied (video, scene, web, picture; also while paused).
- [ ] Right click on a widget in the picture: duplicate, hide, lock, centre, remove; Undo or Ctrl+Z brings a removed one back to its place. Escape leaves the library.
- [ ] The panel's edge can be dragged; its width is kept after a restart, a double click restores it.
- [ ] Moving and sizing on the picture moves and sizes the real one within a second, and dragging on the desktop shows on the picture when the tab is opened again.
- [ ] Panel: another design keeps the place; palettes, colours, a typeface, size and opacity show at once.
- [ ] Under the pointer: faint, hidden. Click what is behind it. Lock. Keep on top.
- [ ] Save an arrangement, change things, use it again.
- [ ] Win+D leaves widgets on screen; a full screen video or game hides them; they return after.
- [ ] Music: the cassette, tuner and turntable follow the player and their drawn buttons work; VU needles move with sound and fall to rest.
- [ ] Weather: a typed city shows within a few seconds. World clock: other cities' times are right.
- [ ] Two monitors with different scaling: pick each in the bar, move a widget to the other.
- [ ] Removing the last widget ends `frame-tools widgets`; quitting the app ends it too.

## Pause rules, portable updates and returning displays (#293, #299, #304, #305, #307)

- [ ] "Free GPU memory when paused" on, "Create wallpaper cache" off, a scene running: with a maximized window that lets the desktop show, or the pause rule below, the last picture stays and nothing turns black.
- [ ] "Pause while an app is in use": the wallpaper stops when a small window has the focus, also after a click on the taskbar, and goes on when the desktop is clicked. The app's own window does not stop it.
- [ ] Two displays, "Pause all displays together": a maximized window on either stops both.
- [ ] Two displays with a wallpaper each: unplug one and plug it in again; its wallpaper is back within a few seconds and the other never restarted.
- [ ] A portable copy of the previous release updates itself, starts again, and has one `.frame-rust-backup-*` folder.
- [ ] Playlists, "Custom time…": type 1 and press Enter; the wallpaper changes after a minute. The time is still there after a restart.
- [ ] Discover, Workshop, "Random": other wallpapers each time it is chosen; scrolling loads more; filters still apply.

## Glass widgets (Windows)

- [ ] A widget of the set Frost shows what is behind it, blurred, and follows when it is dragged and when the wallpaper changes (video, scene, picture, and Windows' own).
- [ ] White letters on it can be read on a very bright wallpaper, and dark ones (palette Milk) on a dark one.
- [ ] In the Widgets tab the library and the desktop's picture show the glass too, also after another wallpaper is applied.
- [ ] Two monitors with different wallpapers: glass shows the one it is on.

## Volume, mute and rules without a restart

- [ ] A scene with music runs. Mute and unmute in the tray and with Ctrl+Alt+M, move the wallpaper's Volume, switch its Wallpaper Audio off and on, change the master volume in Settings and save: the sound follows at once, the scene does not start over, and `frame-tools.exe` keeps its process ID in Task Manager.
- [ ] The same with a video, a YouTube video and a picture with added music. A web page only mutes.
- [ ] Mute, apply another wallpaper, unmute: it starts again once, because it has not loaded its sound. After that it follows too.
- [ ] Two displays, each with a wallpaper that has sound: only one is heard, also after mute and unmute.
- [ ] Quit the app while a wallpaper plays: no `frame-tools.exe` is left.
- [ ] In Settings switch **Minimize to system tray on close**, add a library folder and press **Save & Apply**: the change is there, the wallpaper does not start over and `frame-tools.exe` keeps its process ID. After a changed frame rate it starts again.
- [ ] Two displays, a window maximized on the second, all rules for pausing and muting off. Switch on **Pause on maximized window** and save: the second display stops within a second. Switch it off: it goes on from there. The same with **Pause while an app is in use**, **Mute on maximized window** and, while another program plays, **Mute when another app plays audio**. `frame-tools.exe` keeps its process ID.
- [ ] Add an application rule that mutes, and one that pauses, and bring each program to the front: the rule works at once, also after it is removed, and the process ID stays. Change a rule while the wallpapers are paused by hand: they stay paused, and the rule holds after Play.

## Tray menu and pasting (#315, #350)

- [ ] Right-click the tray icon at 100, 125 and 150 % scaling: the panel stands beside the taskbar, its picture is what the wallpaper shows, each button and page works, arrow keys, Enter and Esc too. It closes on a click elsewhere.
- [ ] Copy a picture in a browser, press Ctrl+V in the window: it is in the library. The same from Import, Paste Image. In the search box Ctrl+V still pastes text.

## Lively wallpapers

- [ ] Drop a Lively `.zip` (Fluids from `rocksdanister/WebGL-Fluid-Simulation`) on the window and apply it: its settings are in the panel, a change shows on the desktop, it follows music and the cursor.

## Pause by hand (Windows)

- [ ] Pause a scene, a video and a web wallpaper from the tray panel: the picture stays. After 10 seconds the memory of `frame-tools.exe` is down (not for web). Play: it goes on from there, without a dark frame. The same with two displays, and with a display plugged in while paused.

## Widgets on Windows 10 (#406)

- [ ] On Windows 10, or Windows 11 23H2: with a wallpaper shown, a widget is seen above the icons and beneath every program, also after Win+D twice, after Explorer was restarted, and when the wallpaper is stopped and started.

## Install folder (#408)

- [ ] Run the installer, pick another folder with Change, finish: the program starts from there.
- [ ] Run a newer installer by hand: the folder page already shows that folder.
- [ ] Update from Settings: only a progress bar, no folder page, the program starts again from the same folder.
