# frame-rust trên GNOME (Wayland)

frame-rust kết xuất hình nền động phía sau mọi cửa sổ trên mỗi màn hình của một phiên GNOME Shell
trên Wayland. Trình tổng hợp của GNOME (Mutter) không có `wlr-layer-shell`, nên frame-rust dùng hai phần:

- **tiến trình xử lý** (`frame-tools run-color`, `run-scene`, `run-live2d`), mở một cửa sổ Wayland thông thường
  cho mỗi màn hình và vẽ vào đó bằng Vulkan;
- một **tiện ích mở rộng GNOME Shell** nhỏ (`linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io`)
  di chuyển các cửa sổ đó ra phía sau mọi thứ, ẩn chúng khỏi Alt-Tab, tổng quan và dash,
  và cho tiến trình xử lý biết con trỏ và các màn hình ở đâu và cửa sổ nào che chúng.

Không có tiện ích mở rộng, tiến trình xử lý từ chối khởi động (nếu không nó sẽ hiện như một cửa sổ thông thường).

## Điều kiện tiên quyết

- Ubuntu 26.04 (GNOME Shell 50) trên Wayland là mục tiêu chính. Tiện ích mở rộng khai báo GNOME
  46 đến 51. GNOME 46 (Ubuntu 24.04) là mức sàn và hoạt động với các giới hạn đã ghi tài liệu. GNOME 51
  (Ubuntu 26.10) đã qua kiểm thử trong máy ảo với kết xuất phần mềm, với một vấn đề còn mở
  (xem "Giới hạn đã biết"). GNOME 47–49 chưa được kiểm thử. Phiên X11 nằm ngoài phạm vi.
- GPU và driver có khả năng Vulkan (`vulkaninfo --summary` liệt kê một thiết bị).
- Công cụ `gnome-extensions` (gói `gnome-shell`, thường được cài sẵn).
- Để dựng từ mã nguồn: xem [Điều kiện tiên quyết để dựng](MANUAL_TESTS.md#build-prerequisites) (`libwayland-dev` cần cho máy khách Wayland).

## Cài tiện ích mở rộng

Các gói `.deb`, Fedora và Arch đã chứa tiện ích mở rộng. Sau khi cài một gói, đăng xuất rồi đăng nhập lại, sau đó
nhấn **Bật** trong thông báo của ứng dụng (hoặc dùng `gnome-extensions enable` bên dưới). Xem
[hướng dẫn người dùng](USER_GUIDE.vi.md#cài-đặt).

Để cài nó thủ công từ một bản sao mã nguồn thay vào đó, chạy từ thư mục gốc của kho mã:

```bash
gnome-extensions pack --extra-source=LICENSE linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io
gnome-extensions install --force frame-rust@zamiul-rashid.github.io.shell-extension.zip
```

Sau đó **đăng xuất rồi đăng nhập lại**. Trên Wayland, shell không tải được tiện ích mở rộng mới cài
vào một phiên đang chạy. Sau khi đăng nhập:

```bash
gnome-extensions enable frame-rust@zamiul-rashid.github.io
gnome-extensions info frame-rust@zamiul-rashid.github.io   # State: ACTIVE
```

Tiện ích mở rộng được bật trong các chế độ phiên `user` và `unlock-dialog` (xem "Câu hỏi cho chủ dự án").

## Chạy hình nền

```bash
cargo run -p frame-tools --release -- run-color --seconds 30
cargo run -p frame-tools --release -- run-scene <scene folder or .pkg>
```

`run-live2d` hoạt động theo cùng cách. Tiến trình xử lý khởi động một cửa sổ cho mỗi màn hình và dừng sạch khi
Ctrl-C. Nhấn Ctrl-C (hoặc đóng terminal) để gỡ hình nền.

### Tiến trình xử lý và tiện ích mở rộng làm gì (và vì sao chúng đăng ký)

1. Tiến trình xử lý kiểm tra tiện ích mở rộng sở hữu `io.github.frame_rust.Wallpaper` trên bus phiên
   và nói giao thức phiên bản 1. Nếu không, nó thoát với `GnomeExtensionMissing` **trước khi** tạo
   bất kỳ cửa sổ nào.
2. Nó gọi `Register()` trên `io.github.frame_rust.Wallpaper1`. Tiện ích mở rộng sau đó chỉ nhận các
   cửa sổ thuộc về một tiến trình xử lý đã đăng ký (nó gắn ID tiến trình của cửa sổ với
   bên gọi). **Vì sao:** bất kỳ chương trình nào khác cũng có thể đặt cùng app id và tiêu đề, và không có kiểm tra này nó
   có thể khiến tiện ích mở rộng ghim, thay đổi kích thước hoặc ẩn một cửa sổ tùy ý.
3. Tiện ích mở rộng gửi `CursorMoved` (tối đa 30 mỗi giây), `MonitorsChanged` và
   `StateChanged` **chỉ** tới các tiến trình xử lý đã đăng ký, không phải mọi chương trình trên bus phiên, và
   `GetState` chỉ trả lời chúng. **Đây không phải kiểm soát truy cập:** bất kỳ chương trình nào trên bus phiên
   của bạn cũng có thể gọi `Register()` rồi đọc, từ `GetState`, màn hình nào có cửa sổ phóng to hết cỡ hoặc
   toàn màn hình, màn hình có bị khóa không, và ID tiến trình, màn hình của cửa sổ đang tập trung
   cùng việc nó có phóng to hết cỡ, toàn màn hình hay che màn hình không. Không tiêu đề hay hình học nào được gửi. Hai mục đầu không được gửi trong lúc
   màn hình bị khóa (`MonitorsChanged` cũng bị giữ lại; tiến trình xử lý đọc lại bố cục bằng
   `GetMonitors` khi cần).
4. Tiến trình xử lý giữ cùng kết nối D-Bus suốt đời của nó, vì việc đăng ký thuộc về
   kết nối đó. Khi tiến trình xử lý thoát, việc đăng ký biến mất.
5. **Khởi động lại tiện ích mở rộng được xử lý.** Việc đăng ký chỉ sống chừng nào thể hiện tiện ích mở rộng
   còn sống. Nếu bạn tắt rồi bật tiện ích mở rộng (hoặc shell khởi động lại), tiện ích mở rộng
   thả các cửa sổ hình nền và quên tiến trình xử lý; tiến trình xử lý theo dõi chủ sở hữu của
   `io.github.frame_rust.Wallpaper`, và khi tiện ích mở rộng trở lại nó kiểm tra `Version` và gọi
   `Register()` lần nữa. Tiện ích mở rộng quét lại các cửa sổ hiện có khi bật, nên cùng các cửa sổ đó được
   nhận lại mà không khởi động lại tiến trình xử lý. Không có tiện ích mở rộng, một cửa sổ hình nền là một
   cửa sổ thông thường che màn hình nền và các ứng dụng, nên sau một giây tiến trình xử lý gỡ
   các cửa sổ của nó (và ngừng giải mã và kết xuất) cho tới khi tiện ích mở rộng trở lại; video sau đó bắt đầu
   từ đầu. Trong giây đó, hoặc một lần khởi động lại ngắn hơn, các cửa sổ có thể được thấy phía trên
   các cửa sổ khác. Không lời gọi nào tới tiện ích mở rộng chờ lâu hơn 5 giây, và nó được thử ba
   lần.

Nhấp chuột vào hình nền được nhận nhưng bị bỏ qua, như trên Windows.

## Tự động tạm dừng

Tiến trình xử lý dùng cùng cài đặt và quy tắc tạm dừng như trên Windows:

| Yếu tố kích hoạt | Nguồn trên Linux |
|---|---|
| Cửa sổ phóng to hết cỡ hoặc toàn màn hình (theo màn hình hoặc tất cả) | tiện ích mở rộng: các cửa sổ trên không gian làm việc đang hoạt động không bị thu nhỏ |
| Khóa màn hình | tiện ích mở rộng, và `LockedHint` của logind cho phiên |
| Tiết kiệm pin | hồ sơ power-profiles-daemon `power-saver` **trong khi** UPower báo `OnBattery` |
| Khi dùng pin | UPower `OnBattery` |
| Quy tắc ứng dụng (tạm dừng, giữ chạy tiếp, tắt tiếng) | tiến trình của cửa sổ đang tập trung; `vlc` và `vlc.exe` đều khớp `/usr/bin/vlc` |

Một dịch vụ bị thiếu đơn giản là không bao giờ tạm dừng. Phiên logind được theo dõi là phiên của `XDG_SESSION_ID`
nếu nó là đồ họa, nếu không là phiên màn hình của người dùng, nên một tiến trình xử lý khởi động qua SSH theo
khóa của desktop. Tiến trình xử lý ghi nhật ký thay đổi trạng thái ở mức `info`
(`FRAME_LOG=info`). Cũng có một công cụ chẩn đoán, được dựng cùng các kiểm thử:

```bash
FRAME_PAUSE_SECONDS=30 cargo test -p frame-desktop-host --lib \
    linux::host::tests::print_pause_states -- --ignored --exact --nocapture
```

Các cửa sổ bị ẩn bởi "Show Desktop" (Super+D trên Ubuntu) không được tính. Phía tiện ích mở rộng có thể được
kiểm tra trong một shell cô lập, mà không dựng frame-rust:

```bash
linux/scripts/headless-gnome.sh start wstate
linux/scripts/headless-gnome.sh run wstate -- python3 linux/scripts/check-window-state.py
linux/scripts/headless-gnome.sh stop wstate
```

Trạng thái cửa sổ là một bổ sung cho giao diện D-Bus (`StateVersion`, `GetState`,
`StateChanged`); `Version` vẫn là 1. Một tiện ích mở rộng cũ hơn vẫn đang tải tiếp tục hoạt động, nhưng
cửa sổ và màn hình khóa của shell sau đó không tạm dừng hình nền (tiến trình xử lý ghi cảnh báo).
**Sau khi cập nhật tiện ích mở rộng, đăng xuất rồi đăng nhập lại.**

Khác biệt so với Windows:

- Một cửa sổ chỉ được tính là phóng to hết cỡ khi nó được phóng to hết cỡ theo cả hai chiều. Một cửa sổ mà một
  tiện ích mở rộng xếp lát kéo giãn trên vùng làm việc chỉ tạm dừng nếu nó đang tập trung và che
  toàn bộ màn hình.
- Không có "toàn màn hình độc quyền" trên Wayland.
- **Hyprland**: backend layer-shell đọc chế độ cửa sổ và không gian làm việc màn hình qua IPC của trình tổng hợp.
  Cửa sổ toàn màn hình nhìn thấy được và cửa sổ phóng to hết cỡ tường minh được tính trên đầu ra riêng của chúng, kể cả
  khi chúng không tập trung. Quy tắc ứng dụng khớp lớp cửa sổ. Khóa yêu cầu trình khóa đặt
  `LockedHint` của logind.
- **Các trình tổng hợp wlr-layer-shell khác** (hoặc Hyprland với IPC không khả dụng): giao thức foreign-toplevel
  không nhận diện đáng tin cậy các không gian làm việc đã ẩn. Chỉ một cửa sổ toàn màn hình đang tập trung mới tạm dừng;
  cửa sổ phóng to hết cỡ không tạm dừng. Quy tắc ứng dụng khớp `app_id` của Wayland.
- Một tiến trình xử lý đang tạm dừng kiểm tra thay đổi mỗi 50 ms (8 ms trong lúc kết xuất).
- Một khi đã tải, tiến trình xử lý hạ ưu tiên của chính nó (nice 5). Linux áp dụng điều này trong một
  cgroup duy nhất, nên nó không khiến hình nền nhường cho một ứng dụng trong phạm vi systemd khác.

## Hình nền video và hình ảnh

```bash
sudo apt install libmpv2      # runtime requirement, loaded at run time (libmpv.so.2)
cargo run -p frame-tools --release -- run-video path/to/loop.mp4
cargo run -p frame-tools --release -- run-video path/to/anim.gif
cargo run -p frame-tools --release -- run-video path/to/picture.png --seconds 30
```

- Video phát qua API kết xuất của libmpv vào cửa sổ hình nền (OpenGL trên EGL). GIF đi qua cùng trình phát và lặp lại. Một hình tĩnh đơn giản được vẽ một lần bởi một tiến trình trợ giúp (`still-frame`) và hiển thị từ bộ nhớ dùng chung mà không cần trình phát; một hình động, trong suốt, đã xoay, HDR hoặc đã điều chỉnh dùng trình phát.
- `--monitor <connector>` phát trên một màn hình, `--scale fill|fit|stretch|center` chọn cách thay tỷ lệ, `--unmute` và `--volume` điều khiển âm thanh (tắt tiếng theo mặc định).
- **Giải mã phần cứng:** video được giải mã trên GPU vẽ hình nền. Trên Intel và AMD đó chỉ là VA-API, nên GPU NVIDIA của laptop được để yên; khi NVIDIA vẽ hình nền, hoặc chế độ hiệu năng cao đang bật, NVDEC được dùng. Không có bộ giải mã dùng được, video được giải mã trên CPU và một cảnh báo nêu tên gói cần cài (`intel-media-va-driver`, hoặc `intel-media-va-driver-non-free` cho AV1; driver của AMD nằm trong `mesa-libgallium`). Kiểm tra giá trị `hwdec=...` trong dòng in sau khi khởi động (`vaapi`, `nvdec`, `nvdec-copy`, hoặc `no`). `--backend software` ép giải mã bằng CPU. Các giá trị `--backend` khác chỉ dành cho Windows và bị bỏ qua.
- Nếu `libmpv.so.2` không tải được, `run-video` thoát với trạng thái 1 và liệt kê các nơi nó đã tìm. `FRAME_MPV_DLL=<path>` hoặc `--mpv-dll <path>` trỏ tới một thư viện cụ thể.
- Giới hạn đã biết: dải 32 px của GNOME 46 và các giới hạn tổng quan ở trên áp dụng.

## Gỡ cài đặt

Một bản cài từ gói được gỡ bằng `sudo apt remove frame-rust` (Fedora: `sudo dnf5 remove frame-rust`; Arch: `sudo pacman -R frame-rust-git`). Một bản sao cài thủ công nằm trong
thư mục nhà của bạn và được ưu tiên hơn bản sao của gói. Gỡ một bản sao cài thủ công bằng:

```bash
gnome-extensions disable frame-rust@zamiul-rashid.github.io
gnome-extensions uninstall frame-rust@zamiul-rashid.github.io
```

Đăng xuất rồi đăng nhập lại để dỡ nó khỏi một phiên đang chạy.

## Xử lý sự cố

| Triệu chứng | Nguyên nhân và cách khắc phục |
|---|---|
| `frame-rust GNOME Shell extension is not ready: missing, switched off, waiting for a new login, or not made for this GNOME version` (`GnomeExtensionMissing`) | Tiện ích mở rộng chưa được cài, chưa được bật, không hỗ trợ phiên bản GNOME này (46 đến 51 được hỗ trợ), được cài sau khi phiên bắt đầu (đăng xuất rồi đăng nhập lại), chạy một phiên bản giao thức khác, hoặc tiến trình xử lý không gọi được `Register()`. Kiểm tra `gnome-extensions info frame-rust@zamiul-rashid.github.io` và `journalctl --user -b /usr/bin/gnome-shell`. |
| Một cửa sổ thông thường có tiêu đề `frame-rust-wallpaper@<monitor>` nhìn thấy được, trong Alt-Tab hoặc trên dash | Tiện ích mở rộng đang tắt, đã khởi động lại và tiến trình xử lý chưa đăng ký lại, hoặc nó không nhận cửa sổ (ví dụ, nó chưa đăng ký). Kiểm tra `gnome-extensions info`, dừng tiến trình xử lý, bật tiện ích mở rộng, và chạy lại. |
| `Wayland error: ...` khi khởi động | Không có màn hình Wayland tới được. frame-rust cần `WAYLAND_DISPLAY` từ một phiên GNOME Wayland; phiên X11 không được hỗ trợ. |
| `this Wayland compositor is not supported on Linux yet` | Trình tổng hợp không có `wlr-layer-shell` và `XDG_CURRENT_DESKTOP` không chứa `GNOME`. |
| `--span` hiển thị một bản sao hình nền cho mỗi màn hình | Kéo dài chưa được triển khai trên Linux; tiến trình xử lý ghi cảnh báo và dùng một cửa sổ cho mỗi màn hình. |

## Giới hạn đã biết

- Hình nền bị **ẩn trong tổng quan Activities**, nơi hiển thị nền GNOME mặc định.
- **Menu chuột phải trên màn hình nền GNOME bị mất** ở nơi không có gì khác che màn hình nền, vì
  hình nền nằm ở nơi nền thường nhận nhấp chuột. Khi biểu tượng màn hình nền của Ubuntu
  được bật, menu của nó ở đó như thường lệ.
- Tiện ích mở rộng di chuyển actor của hình nền vào nhóm nền của shell, phía trên nền mặc định,
  nên mọi thứ khác (biểu tượng màn hình nền, dock, cửa sổ) được vẽ phía trên nó. Điều này dựa vào một
  nội bộ của shell (`Main.layoutManager._backgroundGroup`) có thể thay đổi.
- Trong lúc một hình nền được nhận, tiện ích mở rộng ức chế unredirection (quét trực tiếp), vì
  nếu không Mutter sẽ không vẽ thanh trên cùng và dock trên một hình nền đang ở một mình trên
  màn hình của nó. Sự ức chế được thả trong lúc mọi màn hình có hình nền đều toàn màn hình, nên game
  giữ quét trực tiếp ở đó. Công tắc bao phủ toàn bộ trình tổng hợp: một game toàn màn hình không nhận quét trực tiếp
  trong lúc một màn hình khác hiển thị hình nền.
- **GNOME 46:** `Meta.Window.set_type` không tồn tại, nên tiện ích mở rộng giả lập `skip_taskbar` và
  lọc danh sách ứng dụng thay vào đó. Hình nền vẫn bị ẩn khỏi Alt-Tab, tổng quan và
  dash (đã xác minh trong shell 46 không đầu), nhưng cửa sổ bị giới hạn trong vùng làm việc: nó là
  1920x1048 trên màn hình 1080p và một dải 32 px của nền mặc định vẫn nhìn thấy ở
  dưới cùng.
- **Cắm nóng màn hình có thể làm hình nền khựng tới 5 s.** Khi một màn hình được thêm, tiến trình xử lý
  tạo cửa sổ của nó và chờ cấu hình đầu tiên trước khi vẽ bất cứ gì nữa; việc chờ bị
  giới hạn ở 5 giây, và hình nền trên các màn hình khác không cập nhật trong lúc đó.
- **`Register()` là bảo vệ chống giả mạo, không phải ranh giới bảo mật.** Bất kỳ tiến trình nào của cùng người dùng
  cũng có thể tự đăng ký rồi có một cửa sổ với app id và tiêu đề đúng được nhận. Kiểm tra
  ngăn một chương trình *không liên quan* tái dùng app id và tiêu đề, không hơn. **Tiến trình xử lý Flatpak và hộp cát khác không được hỗ trợ** (ID tiến trình bus báo khác với ID
  shell thấy).
- **Biểu tượng màn hình nền và các tiện ích mở rộng Ubuntu khác:** đã xác minh trong một shell GNOME 50 không đầu với hai
  màn hình, với biểu tượng màn hình nền thật (`ding`), `ubuntu-dock`, `tiling-assistant` và
  `ubuntu-appindicators`. Các biểu tượng ở phía trên hình nền bất kể tiện ích mở rộng nào trong hai tiện ích hoặc
  tiến trình xử lý đến trước, qua các lần khởi động lại biểu tượng màn hình nền, bàn giao tiến trình xử lý, thay đổi màn hình, tỷ lệ và
  không gian làm việc, tổng quan, Show Desktop và tệp mới trên màn hình nền; chúng có thể được
  nhấp, kéo và nhấp chuột phải, và tập trung vào chúng không tạm dừng hình nền. Chưa
  xác minh trên phần cứng thật hoặc trên GNOME 46 với biểu tượng màn hình nền.
- GNOME 47–49 chưa được kiểm thử. NVIDIA và đầu ra KMS thật (không ảo) chưa được kiểm thử.
- Trong lúc kết xuất, tiến trình xử lý thức dậy khoảng 125 lần mỗi giây (nó chờ sự kiện Wayland trong các lát 8 ms để không bao giờ tranh giành socket với trình trình bày Vulkan); 20 lần trong lúc mọi màn hình đang tạm dừng.
- Kéo dài (một hình nền kéo giãn trên mọi màn hình) chưa được triển khai.

## Câu hỏi cho chủ dự án

- **Giấy phép của thư mục tiện ích mở rộng:** GPL-3.0-only như phần còn lại của dự án; `LICENSE` bên cạnh
  `extension.js` là một bản sao của dự án.
- **Gửi lên extensions.gnome.org (EGO):** tiện ích mở rộng được viết để có thể gửi (không
  tiến trình con, không chế độ không an toàn, không eval), nhưng chưa ai gửi nó. EGO yêu cầu một
  giấy phép tương thích GPL và một lần rà soát có thể đặt câu hỏi về chế độ `unlock-dialog` và tên D-Bus.
- **Lý do cho `unlock-dialog`:** tiện ích mở rộng khai báo `session-modes: ["user", "unlock-dialog"]`
  để hình nền tiếp tục chạy (và các cửa sổ vẫn được ghim) trong lúc màn hình khóa được hiển thị,
  thay vì tiện ích mở rộng bị tắt và các cửa sổ nhảy vào lớp cửa sổ thông thường.
  Nó không gửi báo cáo con trỏ trong lúc bị khóa. Nếu chủ dự án thích hồ sơ rà soát chặt hơn,
  bỏ `unlock-dialog` và chấp nhận hình nền biến mất khi khóa.
