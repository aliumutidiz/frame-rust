# Linux manual test list

Checks that need a real Wayland session, real hardware or downloaded media. This is the
Linux counterpart of [`docs/MANUAL_TESTS.md`](../MANUAL_TESTS.md). Copy the tables into your
report and mark each row Pass, Fail or Not run.

## Record for each run

- Commit tested
- `lsb_release -d`, `gnome-shell --version`, `echo $XDG_SESSION_TYPE` (expect `wayland`)
- GPU and driver (`vulkaninfo --summary`)
- Monitors: count, resolutions, scale, orientation; real or virtual
- `dpkg -s libmpv2 | grep Version`

## Build prerequisites

```sh
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libvulkan1 \
  mesa-vulkan-drivers vulkan-tools fonts-dejavu-core libwebkit2gtk-4.1-dev libgtk-3-dev dbus
```

Runtime for video: `sudo apt install libmpv2`.

## Test files

Use files you may use: your own, public domain, or generated. `tests/fixtures/` is gitignored;
never commit media or Wallpaper Engine assets. A web and a scene example are in
[Making wallpapers](MAKE_WALLPAPERS.md).

## Automated checks first

```sh
env -u WAYLAND_DISPLAY -u DISPLAY cargo xtask ci
env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- bash linux/scripts/run-dbus-tests.sh
linux/packaging/build-deb.sh
```

GNOME integration tests run in a private headless GNOME Shell. See the header of
`linux/scripts/headless-gnome.sh`. Do not run those tests against your own desktop session.

`linux/scripts/check-overview.py` checks the wallpaper in the Activities overview in such shells
of its own, with the installed `frame-tools` and the extension of the checkout (about a minute).

## Manager and session lifecycle

With Sway, `swaymsg`, D-Bus and `jq` installed, run:

```sh
linux/scripts/test-wayland-manager.sh
```

This starts a headless Sway compositor, a private D-Bus without service activation
and temporary XDG directories. It checks minimized startup with a saved scene,
single-instance activation, close-to-tray and reopening without a tray host,
early worker failure recovery (including a new Wayland buffer), and worker
termination after a manager crash. It can run alongside a normal desktop session.

The private D-Bus and audio checks also exercise lock state, power state, MPRIS
and PipeWire without changing the active session:

```sh
cargo test --locked -p frame-audio --test private_pulse -- --ignored --nocapture
cargo test --locked -p frame-ui --lib hotkeys::tests
```

Verify the following on Hyprland with a real session when available.

| Action | Expected behavior |
| --- | --- |
| Enable start at login, log out and back in | A single minimized manager restores saved wallpapers |
| Lock and unlock; suspend and resume | Wallpaper follows the selected pause policies and resumes when allowed |
| Enable global shortcuts and accept the portal request | The configured actions work; disabling shortcuts releases the session |
| Copy the lines under the shortcuts in Settings into `hyprland.lua` or `hyprland.conf` | They are in the language of your settings, and the three keys work |
| Decline the portal request and reopen the manager | Shortcuts remain disabled until explicitly enabled again |
| Quit from a visible system tray | Manager and wallpaper workers exit cleanly |

## Native Hyprland regression checks

Run from an active Hyprland session after building the new branch. The smoke script requires
`hyprctl`, `jq`, `ffmpeg` and GNU `timeout`. It creates its own scene and video and temporarily
maps muted wallpapers for a few seconds. Settings and generated files are isolated in a temporary
directory. It does not change compositor configuration, dispatch window commands, install anything
or require the GNOME extension.

```sh
linux/scripts/test-hyprland.sh
```

The script checks the selected layer-shell backend, output count, repeated host configuration,
color rendering on one and all outputs, scene and video rendering, clean process exit and a named
error for an invalid output. It checks actual Wayland buffer attachments. It cannot tell whether
another wallpaper daemon obscures those surfaces, whether the pixels look correct or whether input
is unaffected. Verify those separately on the desktop.

Use the existing pause diagnostic to record transitions while exercising the following steps.
Run in a terminal, then focus the test application. Keep the terminal open until the diagnostic
finishes.

```sh
FRAME_PAUSE_SECONDS=90 cargo test --locked -p frame-desktop-host print_pause_states -- --ignored --nocapture
```

| Action | Expected policy behavior |
| --- | --- |
| Fullscreen a window on the active workspace, then exit fullscreen | Covered output pauses, then resumes |
| Maximize a window, then unmaximize | With pause-on-maximized enabled, covered output pauses, then resumes |
| Switch to a workspace without the fullscreen window; return | Wallpaper resumes while the fullscreen window is hidden, and pauses on return |
| Focus a different output while a fullscreen window remains visible | Covered output stays paused; other outputs remain active |
| Move the fullscreen window to a different output | Old output resumes, new covered output pauses |
| Float a window without covering the output | Wallpaper stays active |
| Run with `FRAME_PAUSE_RULES=app_id=keep` or `app_id=pause` (replace `app_id` with a real Wayland app ID) | Foreground app rule takes effect and clears when focus leaves |
| Stop a live wallpaper with Ctrl+C, then start it again | No stale surface; the worker starts and stops cleanly |
| Move the mouse and type with a non-interactive wallpaper running | Normal windows receive input; the wallpaper remains click-through |

For the existing foreign-toplevel fallback, maximized and visible but unfocused fullscreen windows
are known limitations. Record actual outcomes separately from desired policy behavior. See
[GNOME details](GNOME.md#auto-pause) for the fallback limitations. Rows requiring a second output,
real hotplug or mixed scale are **Not run** unless that hardware is available.

### Interactive wallpaper checks

Run `linux/scripts/test-hyprland-input.sh` to verify a synthetic cursor-aware scene receives
native cursor metadata without requesting image frames. On compositors offering native pointer
input, the following ignored diagnostic temporarily shows a wallpaper and waits for a primary
button press and release on an exposed area:

```sh
FRAME_POINTER_SECONDS=20 cargo test --locked -p frame-desktop-host --lib \
  layer_shell_pointer_click_and_release -- --ignored --nocapture
```

With `gtk-layer-shell` available, use a scratch directory for the WebKit input routing check:

```sh
FRAME_WEB_TEST_DIR=$(mktemp -d) PULSE_PROP=state.restore-props=false \
  cargo test --locked -p frame-web --lib interactive_layer_shell_suppresses_synthetic_clicks \
  -- --ignored --nocapture
```

Use synthetic or locally owned interactive wallpapers for these manual checks.

| Action | Expected behavior |
| --- | --- |
| Move the pointer across a scene with cursor-reactive text, particles or parallax | Effects follow the cursor with correct scaling |
| Click and drag an interactive scene or Live2D surface | Press, drag and release reach the wallpaper while exposed |
| Enable Interactive web wallpapers; click and drag on an exposed web canvas | Native web input fires once per action |
| Disable Interactive web wallpapers | Global hover continues where supported; clicks pass through |
| Focus, type and click in an application above an interactive wallpaper | The application receives input and wallpaper clicks do not fire |
| Pause during interaction, resume, then close and restart | No stuck button state or stale cursor |
| Move between displays, including negative origins and mixed display scales | The pointer maps to the correct wallpaper and local coordinates |

## Install and first start

| Check | Expected |
| --- | --- |
| Install the `.deb` on a clean system | Installs with its dependencies |
| Log out and in, open the app | Notice that the extension is turned off, with **Enable** |
| Press **Enable** | Notice disappears; `gnome-extensions info` shows the extension active |
| Initial Setup | Three steps; choices are kept after **Finish** |

## Wallpapers and library

| Check | Expected |
| --- | --- |
| Video, GIF, animated WebP, picture, web, scene, Live2D, stream | Each shows behind windows and desktop icons |
| Browse Folder: preview, tick, **Add … to library** | Only ticked items are added; nothing is copied |
| Import file, archive, folder; Link Library Folder; rescan | As in the [user guide](USER_GUIDE.md#add-wallpapers) |
| Drag and drop from the Files app | One file imports; a folder or several files open the picker |
| Each Discover source: search, page, download (Wallsflow: browse only) | Works or shows a clear error |
| Wallpaper properties, alignment, speed, volume | Change the running wallpaper |
| **Color & Tone** on a scene, video and web wallpaper | Change the running wallpaper; **Reset** restores it |
| Hide a wallpaper that plays on one display, then **Restore All** in Settings | Only that display stops; the item comes back |
| **Hide the wallpapers that come with Wallpaper Engine** on and off, while one of them plays | They leave the library at once and come back; the one that plays goes on |
| **Favorites from Steam** in Settings, with a public profile, a private one, a wrong link and no network | The favorites that are in the library are added and none is removed; otherwise a message says why |
| **Filter Results**, **With Sound** | Wallpapers with sound of their own or added music; no video with an empty sound track |
| **Filter Results**, **Resolution**, and sorting by **Size on disk** | Only the ticked groups stay; the largest wallpaper is first and each one shows its size; both are as left after a restart |

## Displays (use real monitors when you can)

| Check | Expected |
| --- | --- |
| Different wallpaper on each display | Each keeps its own |
| Default display = All Displays, then **All Displays** / **Clone** | Every display shows it |
| Default display = one display, then **All Displays** / **Clone** | Every display shows it, also after quitting and reopening |
| Vertical and mixed-scale displays | Full coverage, correct size |
| Unplug and plug a display; change layout in **Arrange displays…** | Wallpapers follow, for each wallpaper type, also while paused |

## Behaviour

| Check | Expected |
| --- | --- |
| Maximize, fullscreen, minimize, Show Desktop | Pauses only for maximized or fullscreen, on that display |
| **Pause while an app is in use**: a small window, a dialog of it, an empty workspace, the app's own window (not on KDE Plasma) | Pauses for the first two on every display, plays for the others |
| **Pause all displays together**, two displays: maximize a window on either (GNOME and Hyprland), or make it fullscreen | Both pause |
| Lock and unlock; suspend and resume | Pauses and comes back |
| **Pause** and **Resume** in the app or the tray (KDE Plasma, and Hyprland or another layer-shell desktop); plug in a display while paused | The last picture stays, on the new display too, without sound; the wallpaper goes on from there |
| Power saver on battery; pause on battery | Follows the settings |
| Application rules | Pause, keep running, mute; added and removed while the wallpaper runs |
| Hybrid laptop, video wallpaper, VA-API driver installed | `hwdec` is `vaapi`; `nvidia-smi` does not list `frame-tools` |
| Hybrid laptop without the VA-API driver | `hwdec` is `no`, one warning names the package; NVIDIA unused |
| Hybrid laptop, scene or Live2D wallpaper, low power | `frame-tools` holds no `/dev/nvidia*` handle |
| Video, web and stream on several displays, sound on; maximize a window on the audible one | One audible display; the sound moves to a display that still plays |
| NVIDIA-only system, or high performance mode | `hwdec` is `nvdec` or `nvdec-copy` |
| Sound; same wallpaper on two displays; mute when another app plays | One sound source; no self-mute |
| Mute in the tray and by shortcut; volume and switch of the wallpaper; master volume, **Mute all wallpaper audio** | The sound follows at once; the wallpaper does not start over |
| **Minimize to system tray on close**, **Enable global shortcuts** or a library folder, then **Save & Apply** | The change is there; the wallpaper does not start over |
| **Pause on maximized window**, **Pause while an app is in use**, **Mute on maximized window** or **Mute when another app plays audio** on and off, then **Save & Apply**, with such a window or sound there | It works within a second; the wallpaper does not start over |
| Rotation with and without a playlist | Changes at the chosen interval |
| A playlist and interval of its own on each display, **Next** on one, **Off (Manual)** | Each display follows its own; **Off** never changes |
| Ctrl+Alt+P, M, N, B (GNOME 48+) | Confirmation from GNOME, then they work |
| Tray menu after a few wallpapers: **Previous Wallpaper** twice, a name in **Recent Wallpapers** (GNOME, KDE Plasma, a bar on Hyprland); start frame-rust again | Back and forth between two; the list opens at the first try, follows each change and is kept |
| Tray menu; close window; quit | Wallpaper keeps running after close; quit stops it |
| Start at login, reboot | App starts in the tray with the saved wallpaper |
| Upgrade the `.deb`, log out and in | Settings kept; extension still on |
| `sudo apt remove frame-rust` | Programs and extension gone; user folders stay |

## Try on desktop

| Step | Expected |
| --- | --- |
| Put a different wallpaper on each display, try one on All Displays, press Go back | Each display shows its old wallpaper; `settings.json` unchanged |
| Try, close the window, wait 60 s | Old wallpapers back |
| Try on one display, press Keep, restart the app | Only that display changed |
| Try, kill the app, start it again | Saved wallpapers; `trial` folder in the app's cache is empty |
| Pause, try, press Go back | Old wallpaper back and still paused |
| Try a Wallhaven item, press Keep | Moved to the downloads folder without a second download |
| Try a NASA item, press Cancel while it downloads | Nothing changes; no files left |
| Unplug a display during a try | Goes back and says the displays changed |
| Plug the display back in | Each display shows its saved wallpaper |
| Save a wallpaper for the default display only, unplug that display, plug it back in | The other display shows the wallpaper while it is away; afterwards only the default display does |
| During a try: Apply another, next wallpaper, Stop, playlist due | The try ends as in the user guide; rotation waits |
| Kill the tried wallpaper's `run-wallpaper` process | Old wallpapers back with a message |
| Make the cache's `trial` folder read-only, try a Discover item | Error message; desktop unchanged |
| Fill the disk holding the cache, try a Discover item | Error message; desktop unchanged |
| Reach the button and both bar buttons with Tab, press Enter | Each works |
| Switch the language to Turkish and Chinese | Button, bar and messages are translated |
| Windows: repeat the first eight rows | Same results (not run) |

## What has been run so far

| Area | State |
| --- | --- |
| Ubuntu 26.04, GNOME 50 | Main tested system. Install, uninstall, start at login, tray, pause shortcut and wallpaper types passed in a virtual machine. |
| Ubuntu 26.10, GNOME 51 | Passed in a virtual machine with software rendering. |
| GNOME 46 | Partial checks only; see [known limits](GNOME.md#known-limits). |
| GNOME 47, 48, 49 | Not run |
| Hyprland 0.56.2, Omarchy (Arch), Intel Iris Xe, eDP-1 1920×1080 at 60 Hz and scale 1.25 | PR #92 baseline `7cdd071`: native smoke script passed. Fullscreen paused, switching away resumed, returning paused again, and closing resumed. Maximized window left the wallpaper active (known fallback limitation). Actual desktop input and multi-output behavior were not tested. |
| Several real monitors, real hotplug | Not run (virtual displays only) |
| Drag and drop from a file manager | Not run |
| NVIDIA-only systems | Not run |
| Try on desktop | Headless GNOME 50, virtual displays: go back, keep, timeout, cancel, restart, unplug, crash, full disk. Real monitors and Windows not run. |

## Still pictures

| Step | Expected | Last run |
| --- | --- | --- |
| Apply a JPEG, a PNG and a WebP; `pgrep -af still-frame` after 2 s | The picture shows with the colors of the file; no helper is left | GNOME 51, virtual machine: pass |
| Two displays; set one to scale 1.25, remove one, add it again | The picture is redrawn at the size of each display | GNOME 51, virtual displays: pass |
| A transparent, a rotated and an animated picture, and one moved in the display settings | Same as before the helper: the player shows them | GNOME 51, virtual machine: identical screenshots |
| The same on KDE Plasma, Sway and Hyprland | Same results | Not run |

## Videos inside scenes

Build the test scenes with `ffmpeg`-cut clips packed into `.tex` (`TEXB0004`) files. Check that the video moves; that a stacked transparent video costs no decoding after 2 s (one decoder thread set in `top -H`); and that after covering the wallpaper with a fullscreen window and uncovering it, the video resumes.
