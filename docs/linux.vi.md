# Hỗ trợ Linux thử nghiệm (x86_64)

Hỗ trợ Linux bao gồm ứng dụng quản lý với biểu tượng khay hệ thống của nó, hình nền desktop trên Wayland và các công cụ headless,
trên x86_64. Ứng dụng Windows và các workflow phát hành giữ nguyên hành vi hiện có của chúng.

Trang này dành cho người build hoặc thay đổi code. Để dùng ứng dụng, hãy đọc:

- [Hướng dẫn người dùng](linux/USER_GUIDE.vi.md)
- [Tạo hình nền](linux/MAKE_WALLPAPERS.vi.md)
- [Khắc phục sự cố](linux/TROUBLESHOOTING.vi.md)
- [Chi tiết GNOME và các giới hạn đã biết](linux/GNOME.vi.md)
- [Danh sách kiểm tra thủ công](linux/MANUAL_TESTS.md)

## Các mảnh ghép khớp với nhau thế nào

| Mảnh | Nguồn | Việc |
| --- | --- | --- |
| `frame-rust` (trình quản lý) | `crates/ui` | Cửa sổ, biểu tượng khay hệ thống, cài đặt, thư viện, tải xuống. Khởi động và dừng các worker. |
| `frame-tools run-wallpaper` (worker) | `crates/tools` | Một tiến trình cho mỗi gán hình nền. Vẽ hình nền. |
| Desktop host | `crates/desktop-host` | Cửa sổ hình nền, màn hình và tự tạm dừng trên Wayland |
| Tiện ích mở rộng GNOME Shell | `linux/gnome-shell-extension` | Giữ cửa sổ worker phía sau mọi thứ; báo cáo cửa sổ, khóa và con trỏ qua D-Bus |
| Bộ kết xuất, script, định dạng | `crates/render`, `script`, `scene`, `pkg` | Cảnh và Live2D qua wgpu (Vulkan) |
| Video, web, âm thanh | `crates/video`, `web`, `audio` | libmpv, WebKitGTK, thu PulseAudio và MPRIS |

KDE Plasma 6 dùng [plugin hình nền Frame](linux/USER_GUIDE.vi.md#kde-plasma-6).
GNOME dùng tiện ích mở rộng. Các compositor khác có `wlr-layer-shell` dùng một backend thứ hai (xem phần
Hyprland). Trình quản lý lưu cài đặt, rồi khởi động một worker với `--monitor` cho mỗi
màn hình có hình nền riêng.

## So với Windows

| Tính năng | Linux |
| --- | --- |
| Hình nền video, hình ảnh, GIF, web, cảnh và Live2D | Được hỗ trợ |
| Hình nền ứng dụng (`.exe`) | Không được hỗ trợ |
| Một hình nền kéo dài trên nhiều màn hình | Không được hỗ trợ |
| Tương tác con trỏ | Chuyển động con trỏ GNOME; theo dõi con trỏ layer-shell nơi được hỗ trợ và nhấn trên hình nền tương tác đang lộ ra |
| Tự cập nhật | Không được hỗ trợ; ứng dụng mở trang phát hành |
| Phím tắt toàn cục | Qua cổng desktop; GNOME 48 hoặc mới hơn |
| Thông tin phương tiện cho trình trực quan hóa | Qua MPRIS, không có ảnh bìa album |
| Thanh trượt âm lượng của hình nền web | Không có tác dụng (giống trên Windows) |
| Gói | `.deb`, Fedora `.rpm`, Arch `.pkg.tar.zst` từ workflow phát hành Arch, Arch `PKGBUILD` cho build cục bộ |
| Desktop đã kiểm tra | Chủ yếu GNOME 50; GNOME 51 trong máy ảo; Hyprland chỉ cơ bản |

## Phụ thuộc Ubuntu

Job CI Linux cài những thứ này, và chúng đủ để build và kiểm tra:

```sh
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libvulkan1 \
  mesa-vulkan-drivers fonts-dejavu-core libwebkit2gtk-4.1-dev libgtk-3-dev dbus
```

Chạy cũng cần `libmpv2` cho video.

## Phụ thuộc Arch Linux

Cài các công cụ build, header ALSA, trình nạp Vulkan và phông dự phòng:

```sh
sudo pacman -S --needed base-devel alsa-lib wayland vulkan-icd-loader ttf-dejavu webkit2gtk-4.1 gtk3
```

Dùng Rust stable với Cargo, rustfmt và Clippy. Nếu bạn quản lý Rust qua
rustup, cài toolchain bằng:

```sh
sudo pacman -S --needed rustup
rustup toolchain install stable --component rustfmt --component clippy
```

Cài trình điều khiển Vulkan cho GPU của bạn (ví dụ, `vulkan-intel` cho Intel,
`vulkan-radeon` cho AMD, hoặc trình điều khiển NVIDIA phù hợp). Cho CI hoặc một
máy không có thiết bị kết xuất, cài `vulkan-swrast` và dùng Lavapipe ICD của Mesa. Cả X11 lẫn một compositor Wayland đều không cần cho kết xuất headless.

## Phụ thuộc Fedora

Cài các công cụ build và header, rồi những thứ các kiểm tra cần:

```sh
sudo dnf5 install cargo rust gcc gcc-c++ make pkgconf-pkg-config alsa-lib-devel wayland-devel \
  webkit2gtk4.1-devel gtk3-devel
sudo dnf5 install vulkan-loader mesa-vulkan-drivers dejavu-sans-fonts dbus-daemon
```

Cần Rust 1.85 hoặc mới hơn; rustup cũng dùng được. Chạy cũng cần `mpv-libs` cho video. [RPM spec](../linux/packaging/rpm/frame-rust.spec) liệt kê đầy đủ các phụ thuộc build và runtime.

## Build và kiểm tra

```sh
cargo build --locked --release -p frame-ui -p frame-tools
cargo xtask ci
```

Trên Linux `cargo xtask ci` chạy định dạng workspace, Clippy nghiêm ngặt và kiểm tra
cho mọi crate và `xtask`. Nó dùng `--locked` cho Clippy và kiểm tra. Để khóa cả điểm vào,
chạy `cargo run --locked --package xtask -- ci`, như job CI Linux làm.
Để chỉ chạy kiểm tra khói CLI giả lập, dùng
`cargo test --locked -p frame-tools --test linux_headless`.

Kiểm tra GPU cần một Vulkan ICD hoạt động. Trên máy headless không có bộ chuyển đổi phần cứng, cài `vulkan-swrast` và chọn Lavapipe:

```sh
icd=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)
test -n "$icd" && VK_DRIVER_FILES="$icd" cargo xtask ci
```

Nếu không có thiết bị âm thanh nào, dùng một ALSA null PCM cho kiểm tra vòng đời trình phát âm thanh hiện có (điều này không kiểm tra đầu ra âm thanh vật lý):

```sh
alsa_config=$(mktemp)
printf 'pcm.!default { type null }\n' > "$alsa_config"
ALSA_CONFIG_PATH="$alsa_config" cargo xtask ci
rm "$alsa_config"
```

Các kiểm tra cần dịch vụ D-Bus chạy với mock trên một bus riêng:

```sh
env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- bash linux/scripts/run-dbus-tests.sh
```

`linux/scripts/headless-gnome.sh` khởi động một GNOME Shell headless riêng cho các kiểm tra cần tiện ích mở rộng, mà không động đến phiên desktop của bạn.

## CLI headless

| Lệnh | Mục đích |
| --- | --- |
| `render-scene` | Kết xuất một thư mục cảnh hoặc PKG tại một thời điểm cho trước thành PNG |
| `render-live2d` | Kết xuất một mô hình Live2D cục bộ thành PNG |
| `pkg-extract` | Giải nén kho lưu trữ PKG |
| `tex-to-png` | Giải mã hình ảnh TEX được hỗ trợ |
| `shader-audit` | Dịch và kiểm tra shader Wallpaper Engine cục bộ |
| `compare` | So sánh hai PNG và tùy chọn tạo một hình ảnh khác biệt |
| `list-library` | Khám phá Steam Workshop và các dự án hình nền cục bộ |
| `scene-dump`, `show-config` | Kiểm tra cảnh và cài đặt ứng dụng |

Ví dụ ngoài màn hình tối thiểu (không cần phiên desktop hay tài nguyên Wallpaper Engine):

```sh
scene_dir=$(mktemp -d)
cat > "$scene_dir/scene.json" <<'JSON'
{"general":{"orthogonalprojection":{"width":64,"height":64},"clearcolor":"0.1 0.2 0.3"},"objects":[]}
JSON
cargo run --locked -p frame-tools -- render-scene "$scene_dir" \
  --out "$scene_dir/frame.png" --size 64x64
```

Mở `$scene_dir/frame.png` để kiểm tra kết quả. Cho một cảnh thật, truyền một thư mục cảnh cục bộ hoặc PKG. Dùng `--we-assets <path>` hoặc `FRAME_WE_ASSETS` cho thư mục tài nguyên Wallpaper Engine khi cần.
Không phân phối tài nguyên Wallpaper Engine độc quyền hoặc nội dung Workshop.

## Đường dẫn

| Mục đích | Thư mục cơ sở XDG | Đường dẫn mặc định |
| --- | --- | --- |
| Cài đặt | `XDG_CONFIG_HOME` | `$HOME/.config/frame-rust/settings.json` |
| Danh mục và tải xuống | `XDG_DATA_HOME` | `$HOME/.local/share/frame-rust/{catalog,downloads}` |
| Bộ nhớ đệm | `XDG_CACHE_HOME` | `$HOME/.cache/frame-rust/{thumbs,shader-cache,ui-webview,animated-webp}` |
| Nhật ký | `XDG_STATE_HOME` | `$HOME/.local/state/frame-rust/logs` |
| Khởi động khi đăng nhập | `XDG_CONFIG_HOME` | `$HOME/.config/autostart/io.github.frame_rust.Manager.desktop` |

Linux dùng mặc định khi biến XDG tương ứng chưa đặt, rỗng
hoặc tương đối.

Khám phá Steam kiểm tra `STEAM_PATH`, thư mục `Steam` của thư mục dữ liệu XDG,
`~/.local/share/Steam`, `~/.steam/steam`, `~/.steam/root` và vị trí dữ liệu Steam Flatpak tiêu chuẩn. Nó đọc `steamapps/libraryfolders.vdf` và
`config/libraryfolders.vdf` cho các thư viện bổ sung, gồm một thư viện Workshop riêng. Các ghi đè thư mục tài nguyên và thư viện rõ ràng được giữ lại.

## Hình nền desktop trên GNOME

Trên GNOME (Wayland), `frame-tools run-scene`, `run-color`, `run-live2d` và
`run-video` đặt cửa sổ hình nền phía sau desktop qua một desktop host Wayland và một tiện ích mở rộng GNOME Shell nhỏ. `run-video` phát video, GIF và hình ảnh tĩnh qua `libmpv.so.2` hệ thống (gói Ubuntu `libmpv2`) trên EGL. Cài tiện ích mở rộng và xem các phiên bản GNOME được hỗ trợ trong [docs/linux/GNOME.vi.md](linux/GNOME.vi.md).

## Worker và chẩn đoán

| Lệnh | Mục đích |
| --- | --- |
| `run-wallpaper [id-or-title-or-path]` | Phân giải một hình nền (hoặc hình đã lưu) và chạy trình chạy khớp; đây là thứ ứng dụng quản lý khởi động |
| `run-stream <dir>` | Hình nền luồng YouTube (`stream.json`), được phân giải bằng một `yt-dlp` bên ngoài và phát bằng `libmpv.so.2` |
| `probe-libmpv` | In đường dẫn libmpv đã nạp và phiên bản API khách |
| `probe-desktop` | In các đầu ra, backend đã chọn và liệu tiện ích mở rộng GNOME có trả lời |
| `probe-audio [--seconds N]` | Kiểm tra thu đầu ra âm thanh của máy tính |
| `bench-video <video>` | Phát trên một cửa sổ hình nền thật với giải mã phần cứng và phần mềm và in thống kê |

```sh
frame-tools probe-desktop
frame-tools run-wallpaper /path/to/wallpaper --monitor eDP-1
```

`--monitor` nhận một tên đầu nối (`eDP-1`, `HDMI-A-1`); một tên không rõ là một
lỗi liệt kê các đầu nối đang kết nối. Một màn hình mặc định đã lưu trong cài đặt
mà không kết nối (một laptop tháo dock, hoặc cài đặt viết trên Windows) không phải là
lỗi: `run-wallpaper` cảnh báo và phủ các màn hình đang kết nối. Ctrl+C, `SIGTERM` và `SIGHUP` dừng một
worker sạch với trạng thái thoát 0. `--ready-event <name>` được báo hiệu một lần khi
khung hình đầu tiên của một hình nền cảnh, Live2D, video, GIF, hình ảnh hoặc luồng đã lên, để
trình quản lý có thể cho worker trước nghỉ mà không hiển thị một desktop trống. Một
luồng không hiển thị khung hình nào trong 8 giây vẫn được báo hiệu, kèm một cảnh báo;
video hoặc hình ảnh cũng vậy một khi ít nhất một màn hình hiển thị một hình. Một file video, GIF hoặc
hình ảnh không hiển thị hình nào cả (hỏng, chỉ âm thanh, hoặc một định dạng
`libmpv` không giải mã được) là một lỗi: worker thoát với trạng thái 1 mà không
báo hiệu sự kiện.

WebP động được hiển thị qua web view, vì `libmpv` không giải mã được nó.
Do đó nó cần WebKitGTK và dùng nhiều bộ nhớ hơn các phương tiện khác, bỏ qua
`--speed` và `--fps`, và giữ một bản sao file dưới
`$XDG_CACHE_HOME/frame-rust/animated-webp/` mà không tự động bị gỡ bỏ.

`--span` hiển thị một bản sao hình nền cho mỗi màn hình và ghi nhật ký một cảnh báo; một
hình ảnh kéo dài trên mọi màn hình chưa được triển khai trên Linux.

Nếu compositor thoát hoặc sập, worker thoát với trạng thái 1 và
`lost connection to the compositor`.

Worker viết cảnh báo và lỗi ra stderr, với lỗi nghiêm trọng cuối cùng.
`FRAME_LOG` (hoặc `RUST_LOG`) thay đổi cấp độ, ví dụ `FRAME_LOG=debug`.

`run-stream` cần `yt-dlp` trên `PATH` (Ubuntu: `sudo apt install yt-dlp`) hoặc
`FRAME_YTDLP_PATH`. YouTube thay đổi thường xuyên, nên `yt-dlp` của một bản phân phối có thể
quá cũ; `pipx install yt-dlp` cho bản phát hành hiện tại.

Các giới hạn đã biết của hình nền luồng trên Linux:

- Địa chỉ luồng, mục danh sách phát và đoạn bị giới hạn ở HTTPS như
  đã viết, nhưng chuyển hướng thì không: một máy chủ HTTPS chuyển hướng sang HTTP thường,
  gồm một địa chỉ loopback, được đi theo.
- Chứng chỉ TLS được xác minh theo gói CA hệ thống
  (`ca-certificates`). Không có gói, một luồng không khởi động; một chứng chỉ bị từ chối được báo cáo trên stderr.
- Với một biến proxy đã đặt (`http_proxy` hoặc `https_proxy`), một danh sách phát cũng có thể
  làm trình phát gửi một yêu cầu đường hầm (`CONNECT`) tới một máy chủ nó gọi tên. FFmpeg
  tự nó chỉ đọc `http_proxy`.
- Một luồng phân giải được nhưng không phát được phân giải lại sau 5 đến 60
  giây, và worker thoát với một lỗi sau sáu lần thử lại.
- `SIGKILL` một worker cũng dừng `yt-dlp` và các tiến trình trợ giúp của nó. Một trợ giúp
  tự chuyển sang một nhóm tiến trình hoặc phiên khác không được bao phủ.

Hình nền web chạy trong WebKitGTK phía sau desktop. Trên desktop layer-shell, bật
**Hình nền web tương tác** trong Cài đặt hoặc truyền `--interactive` cho `run-web` hoặc
`run-wallpaper` để nhận nhấn và kéo gốc trên các vùng hình nền đang lộ ra. Cài đặt
mặc định tắt; GNOME tiếp tục chỉ chuyển tiếp chuyển động con trỏ.
Hình nền ứng dụng không được hỗ trợ trên Wayland. `test-gdi-embed` và `bench-wgpu-24h2` kiểm tra
các cơ chế chỉ Windows.

Các kiểm tra worker thật bị bỏ qua mặc định. Chúng cần GNOME shell headless cô lập
và các fixture bị gitignore trong `tests/fixtures/linux`:

```sh
linux/scripts/headless-gnome.sh start demo
linux/scripts/headless-gnome.sh run demo -- cargo test --locked -p frame-tools --test linux_desktop -- --ignored --test-threads=1
linux/scripts/headless-gnome.sh stop demo
```

## Âm thanh

Trình trực quan hóa và tắt tiếng trên âm thanh ứng dụng khác cần `libpulse0` với
`pipewire-pulse` hoặc PulseAudio; không có chúng hình nền vẫn chạy và
trình trực quan hóa vẫn im lặng. Thông tin phương tiện đến từ MPRIS, không có ảnh bìa album.
Texture video trong cảnh, gồm MP4 nhúng, cần `libmpv2`.
`frame-tools probe-audio [--seconds N]` kiểm tra thu.

## Đóng gói

Cho Arch Linux, [công thức gói](../linux/packaging/arch/README.md) build
cả hai chương trình để cài bằng `pacman`. Trình build container đóng gói
commit đã checkout trong một môi trường Arch dùng một lần.

```sh
linux/packaging/build-arch-in-container.sh  # dist/frame-rust-git-*.pkg.tar.zst
linux/packaging/build-deb.sh                # dist/frame-rust_<version>_amd64.deb
linux/packaging/build-rpm-in-container.sh   # dist/frame-rust-<version>-1.fc44.x86_64.rpm and .src.rpm
linux/packaging/build-appimage.sh           # AppDir, plus an AppImage if appimagetool is installed
```

Trình build container Fedora đóng gói cây làm việc: các file được theo dõi như chúng là, cộng các file mới
trong `linux/packaging`. Trên Fedora, `linux/packaging/build-rpm.sh` làm điều tương tự không có container
và cần `rpm-build`, `git` và các `BuildRequires` của
[RPM spec](../linux/packaging/rpm/frame-rust.spec). Bản phát hành Fedora để build trên đó và những bản để
kiểm tra được đặt trong [`rpm/releases.sh`](../linux/packaging/rpm/releases.sh). Để kiểm tra một gói đã build:

```sh
linux/packaging/test-rpm-in-containers.sh dist/frame-rust-*.x86_64.rpm
```

Build Cargo tải xuống các crate đã khóa, nên nó cần truy cập mạng.

`--profile dev` build một gói nhanh chưa tối ưu để kiểm tra. `.deb`
cài cả hai chương trình trong `/usr/lib/frame-rust/` với liên kết trong `/usr/bin`, tiện ích mở rộng GNOME Shell, mục desktop, biểu tượng và siêu dữ liệu AppStream. Nó không có
script bảo trì: sau khi cài, đăng xuất rồi đăng nhập lại. Tiện ích mở rộng khi đó được
cài nhưng tắt; nhấn **Bật** trong thông báo của ứng dụng, hoặc chạy
`gnome-extensions enable frame-rust@zamiul-rashid.github.io`. Các phụ thuộc thư viện của nó đến từ
máy build nó (`dpkg-shlibdeps`), nên build trên bản phát hành cũ nhất bạn muốn hỗ trợ. Đặc biệt, các gói build trên
Ubuntu 26.04 không cài trên 24.04, vì chúng cần `libc6` mới hơn của nó.
`libpulse0` và `yt-dlp` chỉ là phụ thuộc khuyến nghị.

AppImage không đóng gói WebKitGTK/GTK, trình điều khiển GPU, trình nạp Vulkan,
EGL, libmpv hay yt-dlp, và nó không thể cài tiện ích mở rộng GNOME.

Job CI Linux build với WebKitGTK và GTK. `wry` cần WebKitGTK 4.1
2.38 hoặc mới hơn, và crate `gtk` GTK 3.22 hoặc mới hơn (Ubuntu 24.04 có cả hai).

## Tích hợp liên tục và phát hành

Trên mọi push và pull request tới `main`, `.github/workflows/ci.yml` chạy:

| Job | Nó làm gì |
| --- | --- |
| Windows fmt + clippy + test | không thay đổi |
| Linux fmt + clippy + test | `cargo xtask ci`, `shellcheck` trên các script Linux, các kiểm tra D-Bus với dịch vụ mock |
| Linux .deb build + install test | build `.deb` trên Ubuntu 24.04, rồi trong container 24.04 và 26.04 sạch cài nó không có gói khuyến nghị, kiểm tra nó và gỡ bỏ nó |
| Fedora RPM build + install test | build `.rpm` trong một container Fedora 44, rồi trong container Fedora 44 và 45 sạch kiểm tra cài đặt, kết xuất hình nền và gỡ bỏ |
| Arch Linux package build + install test | build `.pkg.tar.zst` trong một container Arch, rồi kiểm tra cài đặt, kết xuất hình nền và gỡ bỏ trong một container Arch sạch |

Các job đóng gói giữ gói Debian như artifact workflow `frame-rust-deb`, gói Fedora như `frame-rust-fedora` và gói Arch như `frame-rust-arch` trong bảy ngày, để người duyệt
có thể thử một pull request mà không build nó. Để chạy các kiểm tra đóng gói cục bộ
với Podman, dùng các lệnh sau với một thư mục `dist` trống. Nếu nó
chứa các gói cũ hơn, truyền đường dẫn kho lưu trữ mới chính xác cho mỗi kiểm tra.

```sh
linux/packaging/build-deb.sh
CONTAINER_ENGINE=podman linux/packaging/test-deb-in-containers.sh dist/*.deb
CONTAINER_ENGINE=podman linux/packaging/build-rpm-in-container.sh
CONTAINER_ENGINE=podman linux/packaging/test-rpm-in-containers.sh dist/frame-rust-*.x86_64.rpm
CONTAINER_ENGINE=podman linux/packaging/build-arch-in-container.sh
CONTAINER_ENGINE=podman linux/packaging/test-arch-in-container.sh dist/frame-rust-git-*.pkg.tar.zst
```

Một gói build cục bộ phụ thuộc vào các thư viện của máy đã build nó, nên kiểm tra 24.04
chỉ qua cho một gói build trên 24.04.

Để phát hành, đặt phiên bản trong `Cargo.toml`, commit, và push thẻ `v<version>`.
`.github/workflows/release.yml` build các file Windows và tạo bản phát hành. Khi điều đó
thành công, các job Debian, Fedora và Arch kiểm tra thẻ khớp với phiên bản workspace, build và kiểm tra các gói tương ứng của chúng, chứng thực chúng và đính kèm chúng vào bản phát hành. Mỗi job có file checksum riêng, `SHA256SUMS-linux.txt` cho Debian, `SHA256SUMS-fedora.txt` cho Fedora và `SHA256SUMS-arch.txt` cho Arch. `SHA256SUMS.txt` giữ như job Windows đã viết, vì
trình cập nhật Windows đọc nó. Nếu một job Linux thất bại, chạy lại job đã thất bại.

Không AppImage nào được phát hành: `build-appimage.sh` không đóng gói WebKitGTK hay libmpv, nên hình ảnh
không khởi động trên một hệ thống không có chúng.

## Hình nền desktop trên Hyprland (thử nghiệm)

Ngoài Plasma, host Wayland chọn backend lớp nền khi compositor
quảng bá `zwlr_layer_shell_v1`. Nếu không, nó dùng tiện ích mở rộng GNOME Shell
trên GNOME. Hyprland không cần tiện ích mở rộng GNOME. Các compositor layer-shell khác chưa được xác minh.

Cài các phụ thuộc Wayland ở trên và trình điều khiển Vulkan của GPU của bạn. Cho hình nền
video, cài libmpv hệ thống và triển khai EGL:

```sh
sudo pacman -S --needed mpv libglvnd
cargo build --locked -p frame-tools
```

Chạy bên trong phiên Hyprland của bạn. Dùng `hyprctl monitors` để tìm tên đầu ra.
Bỏ qua `--monitor` để chạy trên mọi đầu ra; các ví dụ dùng `eDP-1`, nên thay nó
bằng tên đầu nối của bạn.

```sh
target/debug/frame-tools run-color --monitor eDP-1 --seconds 10
target/debug/frame-tools run-scene /path/to/scene --monitor eDP-1 --seconds 10
target/debug/frame-tools run-live2d /path/to/model3.json --monitor eDP-1 --seconds 10
target/debug/frame-tools run-video /path/to/video.mp4 --monitor eDP-1 --seconds 10 --mute
```

Ví dụ cảnh trong phần headless cũng hoạt động như một fixture khói desktop tối thiểu. Dừng mọi daemon hình nền khác nếu nền của nó che frame-rust.
Nhấn Ctrl+C để dừng worker. Không không gian màn hình nào được dành riêng. Bề mặt hình nền không bao giờ yêu cầu
tiêu điểm bàn phím. Hình nền không tương tác cho nhấn xuyên qua; cảnh có trình xử lý con trỏ tương tác, vùng chạm Live2D và nút điều khiển Âm nhạc có thể nhận đầu vào nút chính khi đang lộ ra.

Hình nền nhận biết con trỏ dùng siêu dữ liệu con trỏ `ext-image-copy-capture-v1` của compositor.
Chỉ siêu dữ liệu vị trí được yêu cầu, không có hình ảnh màn hình hay con trỏ. Trên Hyprland không có giao thức
đó, một truy vấn IPC `cursorpos` chỉ đọc có giới hạn cung cấp chuyển động trong khi một hình nền đang hoạt động
cần nó. Tọa độ được dịch sang hình học logic và vật lý của mỗi đầu ra. Nhấn
được giao qua bề mặt Wayland riêng của hình nền; cửa sổ phía trên nó giữ đầu vào của chúng.

Để kiểm tra cấu hình layer-shell và khởi động lặp lại mà không ánh xạ một
hình nền, chạy bên trong một phiên:

```sh
cargo test --locked -p frame-desktop-host layer_shell_host_configures_target_and_restarts -- --ignored --nocapture
```

Cho kết xuất thật, chạy bốn lệnh ở trên và xác minh hình nền
xuất hiện trên đầu ra đã chọn, cửa sổ ứng dụng vẫn phía trên nó, đầu vào
hoạt động bình thường, và hình nền biến mất khi thoát. Lặp lại không có
`--monitor` và kiểm tra cắm nóng màn hình và thay đổi tỷ lệ trên một thiết lập nhiều đầu ra.

Nếu host không thể kết nối, kiểm tra `WAYLAND_DISPLAY` và `XDG_RUNTIME_DIR`. Nếu nó
báo cáo một compositor không được hỗ trợ, kiểm tra nó quảng bá layer-shell.
Cho lỗi khởi tạo Vulkan kiểm tra trình điều khiển GPU đã cài. Cho lỗi video
kiểm tra `libmpv.so.2` có thể được nạp và EGL khả dụng.

### Xác minh gốc

Đã kiểm tra trên Arch Linux x86_64 (Hyprland), với đồ họa Intel Iris Xe và
một đầu ra 1920×1080 ở 60 Hz và tỷ lệ 125%:

- Cấu hình layer-shell và khởi động lặp lại.
- Hình nền màu động và một cảnh giả lập tĩnh qua Vulkan.
- Một video giả lập 640×360, 30 FPS qua libmpv/EGL với giải mã VA-API.
  Video vẫn phía sau cửa sổ ứng dụng mà không chặn đầu vào.
- Ba lần chạy hình nền màu liên tiếp, tắt bằng Ctrl+C, và một trạng thái thoát khác không rõ ràng cho một màn hình không rõ.
- Trên Hyprland 0.56.2, host báo cáo tạm dừng cho cửa sổ toàn màn hình và phóng to hết cỡ. Rời khỏi
  workspace toàn màn hình hoặc đóng cửa sổ tiếp tục nó; quay lại workspace đó tạm dừng
  nó lại. Với Hyprland IPC bị tắt, toàn màn hình đang chọn vẫn tạm dừng qua foreign-toplevel.

Live2D, nội dung cảnh động, cắm nóng nhiều màn hình vật lý, tỷ lệ hỗn hợp
và thay đổi tỷ lệ trực tiếp chưa được xác minh trên Hyprland.

## Giới hạn

- Trên GNOME, hình nền cảnh, Live2D, video, hình ảnh, luồng và web chạy
  qua desktop host ở trên, với các quy tắc tự tạm dừng trong
  [docs/linux/GNOME.vi.md](linux/GNOME.vi.md). Chế độ kéo dài và hình nền ứng dụng
  không được hỗ trợ, và nhấn trên hình nền bị bỏ qua.
- Trên compositor layer-shell, chuyển động con trỏ toàn cục phụ thuộc vào giao thức siêu dữ liệu con trỏ hoặc
  Hyprland IPC. Dự phòng không cung cấp nút chuột toàn cục. Hyprland cũng dùng các socket IPC compositor chỉ đọc của nó để phát hiện cửa sổ toàn màn hình đang hiển thị và phóng to hết cỡ rõ ràng theo từng đầu ra.
  Không có Hyprland IPC, tự tạm dừng chỉ phát hiện một cửa sổ toàn màn hình đang chọn qua foreign-toplevel.
  Hỗ trợ Hyprland là thử nghiệm; xem phạm vi xác minh ở trên.
- Đầu vào cảnh, Live2D và Âm nhạc gốc được worker lấy mẫu. Mất tiêu điểm xóa trạng thái nút đang xếp hàng,
  nên một chạm rất nhanh rồi rời khỏi hình nền trước lần thăm dò tiếp theo có thể bị lỡ.
- Kết xuất chữ Linux dùng phông cảnh hoặc phông dự phòng hệ thống phổ biến.
  Số đo chữ có thể khác phông Windows.
- Không tích hợp X11.
