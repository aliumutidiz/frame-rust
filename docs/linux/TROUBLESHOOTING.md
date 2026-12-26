# frame-rust on Linux: troubleshooting

Each entry gives the symptom, the likely cause and the fix. See also the
[user guide](USER_GUIDE.md).

## First things to try

1. Press **Reload** at the top of the app.
2. If you have just installed or updated, log out and log back in.
3. Apply a plain video. If that works, the problem is with one wallpaper.

If the box at the top says **Worker error**, the text under it is the reason. Point at it to read
all of it.

## No wallpaper shows

| Symptom | Cause | Fix |
|---|---|---|
| **The frame-rust GNOME extension is turned off.** | The extension is installed but off. This is normal after the first install. | Press **Enable** in the notice. |
| **Log out and back in to finish setup.** | GNOME has not loaded the new extension yet. | Log out and back in. |
| **All GNOME extensions are switched off...** | The master switch for extensions is off. | Open the **Extensions** app and turn extensions on. |
| **Wallpapers need the frame-rust GNOME extension...** | The extension files are missing. | Install the `.deb` again, then log out and back in. |
| **...does not support this GNOME version.** | Your GNOME is older than 46 or newer than 51. | Look for a newer frame-rust release. |
| **GNOME could not load the frame-rust extension...** | The extension failed. | Open the **Extensions** app for details, then log out and back in. |
| **Wallpaper failed:** followed by a line about the GNOME extension | As above. The message says which case it is. | Do what the message says, for example press **Enable** in the notice. |
| Terminal error that mentions `GNOME Shell extension is not ready` | As above, including a GNOME version the extension does not support. | See [GNOME.md](GNOME.md#troubleshooting). |
| `Plasma wallpaper compositor did not respond during startup` | Frame tried the available plugin connections but could not reach a working display in time. | Check that **Frame** is selected on the target display in [Desktop and Wallpaper](USER_GUIDE.md#kde-plasma-6), then reapply the wallpaper. If the error persists, log out and back in. |
| Wayland connection error when running under X11 | Frame needs a Wayland session. | Log in to a Wayland session. |
| Worker error about `libmpv` | The video library is missing. | `sudo apt install libmpv2` |
| Worker error `web wallpapers need the WebKit sandbox...` | The sandbox for web wallpapers cannot start. | `sudo apt install bubblewrap xdg-dbus-proxy`. Your system must also allow unprivileged user namespaces. |
| Worker error `Application wallpapers are not supported...` | `.exe` wallpapers cannot run on Linux. | Choose another wallpaper. |
| A wallpaper is gone from the library | Its file or folder was moved or deleted. frame-rust usually does not copy files. | Put it back, or add it again. |
| A scene looks wrong or empty | Many Workshop scenes need the Wallpaper Engine assets. | Set **Settings**, **Library & System**, **Wallpaper Engine assets folder**. |

The web sandbox protects your computer from web pages. You can run web wallpapers without it by
starting the app with `FRAME_ALLOW_UNSANDBOXED_WEB=1`, but only do that with wallpapers you
wrote or fully trust.

## Display problems

| Symptom | Cause | Fix |
|---|---|---|
| A scene freezes or does not follow after you change the monitor layout | GNOME stopped updating the wallpaper window. The app replaces the window by itself within a few seconds. | If it stays stuck, press **Reload** and report it. |
| The wallpaper stops updating for a few seconds when you plug in a monitor | frame-rust waits for the new window. It waits at most 5 seconds. | Wait. |
| The normal GNOME background shows in the Activities overview | Known limit. | None. |
| Right-clicking the desktop does nothing | Known limit: the wallpaper is where the background received clicks. | Keep Ubuntu's desktop icons on; their menu still works. |
| A strip of normal background at the bottom (GNOME 46) | Known limit of GNOME 46. | None. |
| A window called `frame-rust-wallpaper@...` shows in Alt-Tab | The extension is off or was just restarted. | Turn the extension on. If it stays, quit and reopen frame-rust. |

## Sound

| Symptom | Cause | Fix |
|---|---|---|
| No sound | Muted. | Check the Mute button, **Mute all wallpaper audio** and the wallpaper's **Wallpaper Audio** switch. |
| No sound on the second display | The same wallpaper on two displays plays sound once. | This is intended. |
| No sound, visualisers flat, **Mute when another app plays audio** does nothing | PipeWire is running without its PulseAudio part. | `sudo apt install pipewire-pulse libpulse0`, then log out and back in. |
| The volume slider does nothing on a web wallpaper | Known limit. | Use mute, or change the system volume. |

To test sound capture, play some music and run `frame-tools probe-audio --seconds 5`.

## Pausing

| Symptom | Cause | Fix |
|---|---|---|
| The wallpaper is paused when you do not expect it | A window is maximized or fullscreen on that display, or a power or application rule applies. | Check **Settings**, **Playback & Rules**, and the Pause button. |
| It keeps playing under a large window | Only maximized (both directions) or fullscreen windows pause it. | Maximize the window, or add an application rule. |
| Clicking the wallpaper does nothing | Clicks are not passed to wallpapers on Linux. | None. |

## High processor, memory or battery use

- A video needs the graphics driver's VA-API part to be decoded on the graphics processor.
  Without it frame-rust decodes on the processor and logs one warning. On Intel:

  ```bash
  sudo apt install intel-media-va-driver-non-free
  ```

  `intel-media-va-driver` is the free variant and cannot decode AV1. Processors older than
  Broadwell need `i965-va-driver`. AMD and NVIDIA drivers come with the graphics driver.
- Choose a lower preset, or lower **Target framerate**, in **Settings**, **Quality &
  Performance**.
- Videos ignore the frame rate limit. Use a 30 frames per second file no larger than your screen.
- Animated WebP and web pages cost more than a video. Convert an animated WebP to a video if you
  can.
- Turn on **Pause on battery power**.
- Each display with its own wallpaper runs its own program. Fewer wallpapers cost less.

## Shortcuts, tray and window

| Symptom | Cause | Fix |
|---|---|---|
| Ctrl+Alt+P, M, N do nothing | They need GNOME 48 or newer and your confirmation. Another program may use the same keys. | Check **Enable global shortcuts**, and accept GNOME's question. |
| No tray icon | The panel may hide the icon or the tray service may be unavailable. | Launch frame-rust again to reopen the window. On Plasma, check the hidden tray icons. On GNOME, enable AppIndicator in **Extensions**. |
| The window opens despite `--minimized` | Neither the tray nor a second launch could bring the window back, so Frame opened it at startup. | Check that the desktop session is running and the tray is available, then relaunch Frame. |
| The window closed but the wallpaper keeps running | This is **Minimize to system tray on close**. | Use the tray icon, or open frame-rust again. To quit: **Settings**, **Library & System**, **Quit frame-rust**. |

## YouTube and downloads

| Symptom | Cause | Fix |
|---|---|---|
| YouTube download or stream fails | `yt-dlp` is missing or too old. | `sudo apt install yt-dlp`, or get the current version with `pipx install yt-dlp`. |
| A Wallsflow wallpaper has no download button | Wallsflow is browse only. | Download it on the site, then **Import** the file. |
| A `.rar` file does not import | Not supported. | Unpack it yourself, then add the folder. |

## Logs and settings

| What | Where |
|---|---|
| App log | `~/.local/state/frame-rust/logs/frame-rust.log` (older: `frame-rust.prev.log`) |
| Last wallpaper error | `~/.local/state/frame-rust/logs/worker-last.log` |
| Settings | `~/.config/frame-rust/settings.json` |
| Downloads | `~/.local/share/frame-rust/downloads` |

In the app: **Settings**, **Library & System**, **Open Logs Folder**, or **Open Config Folder** at
the top of the Settings page. In the Files app, press **Ctrl + H** to see folders that start with
a dot.

`worker-last.log` is emptied each time a wallpaper starts, so copy it right after a failure.

If the settings file is damaged, frame-rust renames it to `settings.json.bad` and uses the
defaults.

## Reset

This forgets your settings, playlists, favorites, imported wallpapers and linked folders. Downloaded
wallpapers stay.

1. Quit frame-rust.
2. In the Files app, rename `~/.config/frame-rust` to `frame-rust.old`.
3. Open frame-rust. The setup starts again.

## Report a bug

Report at <https://github.com/aliumutidiz/frame-rust/issues>. Include:

- Your Ubuntu (or other system) version and GNOME version (`gnome-shell --version`).
- The frame-rust version (`dpkg -s frame-rust | grep Version`).
- Your graphics card, and the number and layout of your displays.
- The wallpaper type, what you did, what you expected and what happened.
- The relevant lines of the logs.

**Remove private information first.** Logs and the settings file contain folder paths with your
user name, and the names of your wallpapers. Replace them. Do not attach the whole settings file,
and do not attach wallpaper files you may not share.
