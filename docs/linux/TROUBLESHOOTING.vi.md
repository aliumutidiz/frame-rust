# frame-rust trên Linux: xử lý sự cố

Mỗi mục đưa ra triệu chứng, nguyên nhân có thể và cách khắc phục. Xem thêm
[hướng dẫn người dùng](USER_GUIDE.vi.md).

## Việc nên thử trước

1. Nhấn **Tải lại** ở trên cùng của ứng dụng.
2. Nếu bạn vừa cài đặt hoặc cập nhật, đăng xuất rồi đăng nhập lại.
3. Áp dụng một video đơn giản. Nếu nó hoạt động, vấn đề nằm ở một hình nền.

Nếu ô ở trên cùng ghi **Lỗi tiến trình xử lý**, dòng chữ bên dưới nó là lý do. Di chuột vào nó để đọc
toàn bộ.

## Không hiện hình nền nào

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| **Tiện ích mở rộng GNOME của frame-rust đang bị tắt.** | Tiện ích mở rộng đã được cài nhưng đang tắt. Điều này bình thường sau lần cài đầu tiên. | Nhấn **Bật** trong thông báo. |
| **Đăng xuất rồi đăng nhập lại để hoàn tất thiết lập.** | GNOME chưa tải tiện ích mở rộng mới. | Đăng xuất rồi đăng nhập lại. |
| **Mọi tiện ích mở rộng GNOME đều đang tắt...** | Công tắc chính cho tiện ích mở rộng đang tắt. | Mở ứng dụng **Extensions** và bật tiện ích mở rộng lên. |
| **Hình nền cần tiện ích mở rộng GNOME của frame-rust...** | Các tệp tiện ích mở rộng bị thiếu. | Cài lại gói, rồi đăng xuất và đăng nhập lại. |
| **...không hỗ trợ phiên bản GNOME này.** | GNOME của bạn cũ hơn 46 hoặc mới hơn 51. | Tìm một bản phát hành frame-rust mới hơn. |
| **GNOME không tải được tiện ích mở rộng frame-rust...** | Tiện ích mở rộng bị lỗi. | Mở ứng dụng **Extensions** để xem chi tiết, rồi đăng xuất và đăng nhập lại. |
| **Hình nền bị lỗi:** tiếp theo là một dòng về tiện ích mở rộng GNOME | Như trên. Thông báo cho biết đó là trường hợp nào. | Làm theo thông báo, ví dụ nhấn **Bật** trong thông báo. |
| Lỗi terminal nhắc tới `GNOME Shell extension is not ready` | Như trên, bao gồm phiên bản GNOME mà tiện ích mở rộng không hỗ trợ. | Xem [GNOME.vi.md](GNOME.vi.md#xử-lý-sự-cố). |
| `Plasma wallpaper compositor did not respond during startup` | Frame đã thử các kết nối plugin khả dụng nhưng không tới được một màn hình hoạt động kịp lúc. | Kiểm tra **Frame** đã được chọn trên màn hình đích trong [Desktop and Wallpaper](USER_GUIDE.vi.md#kde-plasma-6), rồi áp dụng lại hình nền. Nếu lỗi vẫn còn, đăng xuất rồi đăng nhập lại. |
| Lỗi kết nối Wayland khi chạy dưới X11 | Frame cần một phiên Wayland. | Đăng nhập vào một phiên Wayland. |
| Lỗi tiến trình xử lý về `libmpv` | Thư viện video bị thiếu. | Ubuntu: `sudo apt install libmpv2`. Fedora: `sudo dnf5 install mpv-libs`. |
| Lỗi tiến trình xử lý `web wallpapers need the WebKit sandbox...` | Hộp cát cho hình nền web không khởi động được. | `sudo apt install bubblewrap xdg-dbus-proxy` (Fedora: `sudo dnf5 install bubblewrap xdg-dbus-proxy`). Hệ thống của bạn cũng phải cho phép không gian tên người dùng không đặc quyền. |
| Lỗi tiến trình xử lý `Application wallpapers are not supported...` | Hình nền `.exe` không chạy được trên Linux. | Chọn hình nền khác. |
| Một hình nền biến mất khỏi thư viện | Tệp hoặc thư mục của nó đã bị di chuyển hoặc xóa. frame-rust thường không sao chép tệp. | Đặt nó trở lại, hoặc thêm lại. |
| Một cảnh trông sai hoặc trống | Nhiều cảnh Workshop cần tài nguyên Wallpaper Engine. | Đặt **Cài đặt**, **Thư viện & Hệ thống**, **Thư mục tài nguyên Wallpaper Engine**. |

Hộp cát web bảo vệ máy tính của bạn khỏi các trang web. Bạn có thể chạy hình nền web mà không có nó bằng cách
khởi động ứng dụng với `FRAME_ALLOW_UNSANDBOXED_WEB=1`, nhưng chỉ làm vậy với hình nền bạn
tự viết hoặc hoàn toàn tin tưởng.

## KDE Plasma với card NVIDIA: Plasma khởi động lại liên tục

Một số driver NVIDIA rò rỉ một bộ mô tả tệp cho mỗi khung hình trong một chương trình hiển thị bộ đệm đồ họa,
điều Plasma làm với một hình nền
([NVIDIA/egl-wayland#196](https://github.com/NVIDIA/egl-wayland/issues/196)). Sau khoảng một phút
`plasmashell` chạm giới hạn của nó, ghi nhật ký `Too many open files` và khởi động lại.

Cho tới khi driver được sửa, tắt đồng bộ tường minh của NVIDIA cho Plasma sẽ ngăn điều đó:

```bash
mkdir -p ~/.config/systemd/user/plasma-plasmashell.service.d
printf '[Service]\nEnvironment=__NV_DISABLE_EXPLICIT_SYNC=1\n' > ~/.config/systemd/user/plasma-plasmashell.service.d/nvidia-explicit-sync.conf
systemctl --user daemon-reload
systemctl --user restart plasma-plasmashell
```

Nếu thứ gì đó trên màn hình nền bắt đầu nhấp nháy, xóa tệp đó và khởi động lại Plasma lần nữa.

## Sự cố màn hình

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| Một cảnh đóng băng hoặc không theo kịp sau khi bạn thay đổi bố cục màn hình | GNOME ngừng cập nhật cửa sổ hình nền. Ứng dụng tự thay thế cửa sổ trong vài giây. | Nếu nó vẫn kẹt, nhấn **Tải lại** và báo cáo. |
| Hình nền ngừng cập nhật vài giây khi bạn cắm một màn hình | frame-rust chờ cửa sổ mới. Nó chờ tối đa 5 giây. | Chờ. |
| Nền GNOME thông thường hiện trong tổng quan Activities | Giới hạn đã biết. | Không có. |
| Nhấp chuột phải vào màn hình nền không làm gì | Giới hạn đã biết: hình nền nằm ở nơi nền nhận nhấp chuột. | Giữ biểu tượng màn hình nền của Ubuntu bật; menu của chúng vẫn hoạt động. |
| Một dải nền thông thường ở dưới cùng (GNOME 46) | Giới hạn đã biết của GNOME 46. | Không có. |
| Một cửa sổ tên `frame-rust-wallpaper@...` hiện trong Alt-Tab | Tiện ích mở rộng đang tắt hoặc vừa khởi động lại. | Bật tiện ích mở rộng lên. Nếu nó vẫn còn, thoát và mở lại frame-rust. |

## Âm thanh

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| Không có tiếng | Đã tắt tiếng. | Kiểm tra nút Tắt tiếng, **Tắt tiếng mọi hình nền** và công tắc **Âm thanh hình nền** của hình nền. |
| Không có tiếng trên màn hình thứ hai | Cùng một hình nền trên hai màn hình phát tiếng một lần. | Đây là chủ đích. |
| Không có tiếng, trình trực quan hóa phẳng, **Tắt tiếng khi ứng dụng khác phát âm thanh** không làm gì | PipeWire đang chạy mà không có phần PulseAudio của nó. | `sudo apt install pipewire-pulse libpulse0`, rồi đăng xuất và đăng nhập lại. |
| Thanh trượt âm lượng không làm gì trên hình nền web | Giới hạn đã biết. | Dùng tắt tiếng, hoặc thay đổi âm lượng hệ thống. |

Để kiểm tra thu âm thanh, phát một ít nhạc và chạy `frame-tools probe-audio --seconds 5`.

## Tạm dừng

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| Hình nền bị tạm dừng khi bạn không mong đợi | Một cửa sổ đang phóng to hết cỡ hoặc toàn màn hình trên màn hình đó, hoặc một quy tắc nguồn điện hay ứng dụng áp dụng. | Kiểm tra **Cài đặt**, **Phát lại & Quy tắc**, và nút Tạm dừng. |
| Nó vẫn phát dưới một cửa sổ lớn | Chỉ cửa sổ phóng to hết cỡ (cả hai chiều) hoặc toàn màn hình mới tạm dừng nó. | Phóng to hết cỡ cửa sổ, hoặc thêm một quy tắc ứng dụng. |
| Nhấp vào hình nền không làm gì | Nhấp chuột không được truyền tới hình nền trên Linux. | Không có. |

## CPU, bộ nhớ hoặc pin dùng nhiều

- Một video cần phần VA-API của driver đồ họa để được giải mã trên bộ xử lý đồ họa.
  Không có nó frame-rust giải mã trên bộ xử lý và ghi một cảnh báo. Trên Intel:

  ```bash
  sudo apt install intel-media-va-driver-non-free
  ```

  `intel-media-va-driver` là biến thể miễn phí và không giải mã được AV1. Bộ xử lý cũ hơn
  Broadwell cần `i965-va-driver`. Driver AMD và NVIDIA đi kèm driver đồ họa.
- Chọn thiết lập sẵn thấp hơn, hoặc hạ **Tốc độ khung hình mục tiêu**, trong **Cài đặt**, **Chất lượng &
  Hiệu năng**.
- Video bỏ qua giới hạn tốc độ khung hình. Dùng tệp 30 khung hình mỗi giây không lớn hơn màn hình của bạn.
- WebP động và trang web tốn hơn một video. Chuyển một WebP động thành video nếu bạn
  có thể.
- Bật **Tạm dừng khi dùng pin**.
- Mỗi màn hình với hình nền riêng chạy chương trình riêng của nó. Ít hình nền hơn tốn ít hơn.

## Phím tắt, khay hệ thống và cửa sổ

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| Ctrl+Alt+P, M, N không làm gì | Chúng cần GNOME 48 trở lên và xác nhận của bạn. Một chương trình khác có thể dùng cùng phím. | Kiểm tra **Bật phím tắt toàn cục**, và chấp nhận câu hỏi của GNOME. |
| Không có biểu tượng khay hệ thống | Bảng điều khiển có thể ẩn biểu tượng hoặc dịch vụ khay hệ thống có thể không khả dụng. | Mở lại frame-rust để mở lại cửa sổ. Trên Plasma, kiểm tra các biểu tượng khay hệ thống đã ẩn. Trên GNOME, bật AppIndicator trong **Extensions**. |
| Cửa sổ mở dù có `--minimized` | Cả khay hệ thống lẫn lần mở thứ hai đều không đưa cửa sổ trở lại được, nên Frame đã mở nó khi khởi động. | Kiểm tra phiên desktop đang chạy và khay hệ thống khả dụng, rồi mở lại Frame. |
| Cửa sổ đã đóng nhưng hình nền vẫn chạy | Đây là **Thu nhỏ xuống khay hệ thống khi đóng**. | Dùng biểu tượng khay hệ thống, hoặc mở lại frame-rust. Để thoát: **Cài đặt**, **Thư viện & Hệ thống**, **Thoát frame-rust**. |

## YouTube và tải xuống

| Triệu chứng | Nguyên nhân | Cách khắc phục |
|---|---|---|
| Tải xuống hoặc phát trực tuyến YouTube thất bại | `yt-dlp` bị thiếu hoặc quá cũ. | Ubuntu: `sudo apt install yt-dlp`. Fedora: `sudo dnf5 install yt-dlp`. Hoặc lấy phiên bản hiện tại bằng `pipx install yt-dlp`. |
| Một hình nền Wallsflow không có nút tải xuống | Wallsflow chỉ để duyệt. | Tải nó trên trang web, rồi **Nhập** tệp. |
| Một tệp `.rar` không nhập được | Không được hỗ trợ. | Tự giải nén, rồi thêm thư mục. |

Lỗi "xác minh bot" là YouTube từ chối kết nối. Bạn có thể tái hiện nó ngoài
ứng dụng bằng `yt-dlp -F <url>`. `yt-dlp` cũng muốn một môi trường chạy JavaScript: nó chỉ bật Deno theo
mặc định, và Fedora 44 không đóng gói Deno.

## Nhật ký và cài đặt

| Cái gì | Ở đâu |
|---|---|
| Nhật ký ứng dụng | `~/.local/state/frame-rust/logs/frame-rust.log` (cũ hơn: `frame-rust.prev.log`) |
| Lỗi hình nền gần nhất | `~/.local/state/frame-rust/logs/worker-last.log` |
| Cài đặt | `~/.config/frame-rust/settings.json` |
| Tải xuống | `~/.local/share/frame-rust/downloads` |

Trong ứng dụng: **Cài đặt**, **Thư viện & Hệ thống**, **Mở thư mục nhật ký**, hoặc **Mở thư mục cấu hình** ở
trên cùng của trang Cài đặt. Trong ứng dụng Files, nhấn **Ctrl + H** để thấy các thư mục bắt đầu bằng
một dấu chấm.

`worker-last.log` bị làm trống mỗi lần một hình nền khởi động, nên sao chép nó ngay sau một lỗi.

Nếu tệp cài đặt bị hỏng, frame-rust đổi tên nó thành `settings.json.bad` và dùng
mặc định.

## Đặt lại

Điều này quên cài đặt, danh sách phát, mục yêu thích, hình nền đã nhập và thư mục đã liên kết của bạn. Hình nền đã tải xuống
vẫn còn.

1. Thoát frame-rust.
2. Trong ứng dụng Files, đổi tên `~/.config/frame-rust` thành `frame-rust.old`.
3. Mở frame-rust. Thiết lập bắt đầu lại.

## Báo lỗi

Báo cáo tại <https://github.com/aliumutidiz/frame-rust/issues>. Bao gồm:

- Phiên bản Ubuntu (hoặc hệ thống khác) và phiên bản GNOME của bạn (`gnome-shell --version`).
- Phiên bản frame-rust (`dpkg -s frame-rust | grep Version`, hoặc `rpm -q frame-rust` trên Fedora).
- Card đồ họa của bạn, và số lượng cùng bố cục các màn hình của bạn.
- Loại hình nền, bạn đã làm gì, bạn mong đợi gì và điều gì đã xảy ra.
- Các dòng nhật ký liên quan.

**Gỡ thông tin riêng tư trước.** Nhật ký và tệp cài đặt chứa đường dẫn thư mục với tên người dùng
của bạn, và tên các hình nền của bạn. Thay thế chúng. Đừng đính kèm toàn bộ tệp cài đặt,
và đừng đính kèm tệp hình nền bạn có thể không được chia sẻ.
