<p align="center"><strong>English</strong> | <a href="README.vi.md">Tiếng Việt</a></p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="docs/assets/hero.webp" alt="Six desktops, one after another: an enchanted forest with glass widgets, a cafe at night with a nixie clock, a field of red flowers with paper scenes, a cable car over city lights, a blue night with thin white lines, and a cat at a window" width="100%" /></a>
</p>

<h1 align="center">frame-rust</h1>

<p align="center">
  Live wallpapers and desktop widgets for Windows, written in Rust.<br />
  It plays the Wallpaper Engine scenes you already have. Free and open source.
</p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="docs/assets/button-windows.svg" alt="Download for Windows" height="46" /></a>
  &nbsp;
  <a href="#linux-experimental"><img src="docs/assets/button-linux.svg" alt="Get it for Linux, experimental" height="46" /></a>
</p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="https://img.shields.io/github/v/release/aliumutidiz/frame-rust?style=flat&amp;logo=github&amp;logoColor=ffffff&amp;label=release&amp;labelColor=20242b&amp;color=c84b14" alt="Latest release" height="26" /></a>&nbsp;
  <a href="https://github.com/aliumutidiz/frame-rust/releases"><img src="https://img.shields.io/github/downloads/aliumutidiz/frame-rust/total?style=flat&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSIjZmZmZmZmIiBzdHJva2Utd2lkdGg9IjIuNCIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMTIgM3YxMm0wIDBsLTUtNW01IDVsNS01TTQgMjBoMTYiLz48L3N2Zz4%3D&amp;label=downloads&amp;labelColor=20242b&amp;color=15803d" alt="Total downloads" height="26" /></a>&nbsp;
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--only-1d4ed8?style=flat&amp;logo=opensourceinitiative&amp;logoColor=ffffff&amp;labelColor=20242b" alt="License: GPL-3.0-only" height="26" /></a>&nbsp;
  <a href="https://rustyard.store/apps/frame-rust/"><img src="https://rustyard.store/badge.svg" alt="Listed on Rustyard" height="26" /></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/426431?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-426431" target="_blank" rel="noopener noreferrer">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/426431/daily?language=Rust&amp;theme=dark" />
      <img src="https://trendshift.io/api/badge/trendshift/repositories/426431/daily?language=Rust" alt="frame-rust on Trendshift: Rust repository of the day" width="250" height="55" />
    </picture>
  </a>
</p>

Everything in the picture above was drawn by frame-rust: the scenes, the rain on the cafe window, and the widgets on top. The glass clock blurs the forest that is really behind it.

## Your wallpapers

If you use Wallpaper Engine, your Steam subscriptions are already in the library when you open the app. Scenes keep their particles, puppets, 3D models, scripts and sound. If you don't, videos, pictures, web pages, Live2D models and even whole programs work without it, and Discover finds free ones on Wallhaven, NASA, Wikimedia Commons and MotionBGs.

<p align="center">
  <img src="docs/assets/library.webp" alt="The library, with a wallpaper picked and its settings beside it" width="100%" />
</p>

You can try a wallpaper on the real desktop before keeping it; after a minute it goes back by itself. Each monitor can have its own, or one can stretch across all of them. Playlists change them on a timer or by the time of day, and OLED care moves on to the next one before any has been up too long. While music plays, the wallpaper can become the record that is spinning.

Want to keep your favourite scene behind the song? In **Music → Appearance → Background**, pick a Wallpaper Engine scene from your library. The scene stays silent while the album cover, track details and visualizer appear over it. [How to use scenes in Music](docs/music/README.md).

## Your desktop

There are 119 widgets: clocks, weather, music players, calendars and system meters. They are drawn after real things, so a pilot's watch, a till receipt and a neon sign can hang on the same wall.

<p align="center">
  <img src="docs/assets/widgets.webp" alt="Seventeen of the widgets on a desert at night: a pilot's watch, a turntable, a nixie clock, a tear-off calendar, an enamel street sign, a cassette, a floating pixel island, a receipt and more" width="100%" />
</p>

Move them around on a picture of your desktop, change their colours and typefaces, or write one yourself: a widget is a folder with [one JSON file](docs/widgets/FORMAT.md), and saving it updates the desktop. Widgets are on Windows only for now.

## And then it gets out of the way

A wallpaper should not cost you a game or an hour of battery. It pauses when a fullscreen or maximized window covers it, on battery saver and on the lock screen. Closing the window frees the whole interface.

| Running, on a 1080p laptop | In use | Committed |
| :--- | ---: | ---: |
| The app, closed to the tray | under 1 MB | 5 MB |
| A picture | 12 MB | 151 MB |
| Ten widgets, with their clocks, weather and sound | 18 MB | 26 MB |
| [In The Early Morning Forest](https://steamcommunity.com/sharedfiles/filedetails/?id=1959836574), a scene with 11 particle systems | 29 MB | 153 MB |
| [Stray Feline](https://steamcommunity.com/sharedfiles/filedetails/?id=3085606089), the cat above | 36 MB | 284 MB |
| [Lofi Cafe](https://steamcommunity.com/sharedfiles/filedetails/?id=2370927443), the cafe above, 55 layers | 134 MB | 474 MB |

In use is the memory column of Task Manager. Committed is everything the app has reserved, including what it has handed back to Windows for now. Windows 11, 30 FPS, 28 December 2026; graphics memory comes on top. [How it was measured, and older numbers](docs/PERFORMANCE.md).

There is no account, no telemetry and nothing to pay for.

## Download

### Windows

Windows 10 or 11. From the [latest release](https://github.com/aliumutidiz/frame-rust/releases/latest) take the installer, `frame-rust-*-win64-setup.msi`, or the portable `.zip`.

Free code signing for official Windows releases is provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org); see the [code signing policy](CODE_SIGNING_POLICY.md) for team roles and privacy. Version 3.7.0 and earlier are not signed yet: SmartScreen may ask before the first start, and an antivirus now and then flags a new release by mistake. GitHub builds every file from this repository, and you can check that yours is one of them:

```powershell
gh attestation verify <the file you downloaded> --repo aliumutidiz/frame-rust
```

<a id="linux"></a>

### Linux (experimental)

Newer than the Windows version, and expect rough edges. It is tested mostly on Ubuntu 26.04 with GNOME 50, and also runs on KDE Plasma 6, Arch and Hyprland. Releases have a `.deb`, a Fedora `.rpm` and an Arch package; the [Linux guide](docs/linux/USER_GUIDE.md) has the steps for each desktop and what does not work there yet.

On Fedora, install the downloaded `.rpm`, log out and in, then turn the GNOME extension on (GNOME only):

```sh
sudo dnf5 install ./frame-rust-<version>-1.fc44.x86_64.rpm
gnome-extensions enable frame-rust@zamiul-rashid.github.io
```

There is no package repository, so there are no automatic updates: [install the newer file](docs/linux/USER_GUIDE.md#fedora) the same way. Remove it with `sudo dnf5 remove frame-rust`.

### macOS

[@ExorTek](https://github.com/ExorTek) maintains a port for Apple Silicon in [frame-rust-for-mac](https://github.com/ExorTek/frame-rust-for-mac).

### Do I need Wallpaper Engine?

Only for its scenes and the Steam Workshop: their stock shaders and your subscriptions are read from your own installation. Everything else works without it. YouTube needs [`yt-dlp`](https://github.com/yt-dlp/yt-dlp).

<details>
<summary>What it can play, in detail</summary>

| Type | What works |
| --- | --- |
| **Scene (2D and 3D)** | Wallpaper Engine `.pkg`, `.tex` and `.mdl` assets: effects, particles, puppet warp, 3D models, SceneScript, sound, audio reactivity, media info and Workshop presets |
| **Video and pictures** | `MP4`, `MKV`, `WebM`, `MOV`, `AVI`, `GIF`, `PNG`, `JPG`, `WebP`, hardware decoded |
| **Web** | HTML/JS wallpapers with Wallpaper Engine's web API: properties, audio spectrum, media metadata, FPS cap |
| **Live2D** | Cubism 3, 4 and 5 (`.model3.json`, `.zip`, `.7z`) with physics, blinking, idle motions, cursor tracking and hit areas |
| **Application** | Any Windows `.exe`, embedded behind the icons and closed cleanly with the app (Windows only) |
| **YouTube** | Stream or download through your own [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) |

</details>

## Known limitations

Not every scene looks exactly as it does in Wallpaper Engine. Some effects, custom shaders and lighting cases differ, and 3D shadows and ambient occlusion are simplified. Live2D means Cubism 3 to 5. If a wallpaper looks wrong, [open an issue](https://github.com/aliumutidiz/frame-rust/issues) with its Workshop ID and a screenshot; most fixes started that way.

The interface speaks English, Turkish, Spanish, French, Vietnamese, Arabic, Persian, Russian and Simplified Chinese.

## The people behind it

A good part of this came from people who sent a pull request or a careful bug report. If you want to be one of them, start with [CONTRIBUTING.md](CONTRIBUTING.md) and [how to build it](docs/BUILDING.md).

<a href="https://github.com/aliumutidiz/frame-rust/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=aliumutidiz/frame-rust" alt="Contributors to frame-rust" />
</a>

<a href="https://www.star-history.com/?repos=aliumutidiz%2Fframe-rust&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&theme=dark&legend=top-left" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
   <img alt="Star history chart" src="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
 </picture>
</a>

## Wallpapers shown

The artwork belongs to its authors on Steam Workshop. It is here only to show what the app plays; no wallpaper is part of this repository or of the releases. If one of these is yours and you would rather not have it here, open an issue and it will be removed.

[Enchanted Forest](https://steamcommunity.com/sharedfiles/filedetails/?id=3020594952) · [Lofi Cafe](https://steamcommunity.com/sharedfiles/filedetails/?id=2370927443) · [Red flowers](https://steamcommunity.com/sharedfiles/filedetails/?id=3220033627) · [Teleférico](https://steamcommunity.com/sharedfiles/filedetails/?id=3852890802) · [Moonlight](https://steamcommunity.com/sharedfiles/filedetails/?id=3293156956) · [Stray Feline](https://steamcommunity.com/sharedfiles/filedetails/?id=3085606089) · [Desert at night](https://steamcommunity.com/sharedfiles/filedetails/?id=1960765686) · the covers are cut from [this sea at night](https://steamcommunity.com/sharedfiles/filedetails/?id=3856530293)

## License and disclaimer

- Licensed under the [GNU General Public License v3.0 (`GPL-3.0-only`)](LICENSE). Releases up to `v2.5.0` were dual licensed `MIT OR Apache-2.0`; those notices are kept in [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt).
- File parsers and shader translation are written from scratch from independent [format notes](docs/formats/). No Wallpaper Engine assets or shaders and no Live2D Cubism SDK binaries are bundled.
- `frame-rust` is an independent project, not affiliated with or endorsed by Wallpaper Engine, Steam, Valve or Live2D Inc.
