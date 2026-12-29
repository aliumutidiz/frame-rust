<p align="center"><a href="README.md">English</a> | <strong>Tiếng Việt</strong></p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="docs/assets/hero.webp" alt="Sáu màn hình nền nối tiếp nhau: một khu rừng huyền ảo với các widget kính, một quán cà phê ban đêm với đồng hồ nixie, một cánh đồng hoa đỏ với các cảnh giấy, một cáp treo trên ánh đèn thành phố, một đêm xanh với những đường trắng mảnh, và một chú mèo bên cửa sổ" width="100%" /></a>
</p>

<h1 align="center">frame-rust</h1>

<p align="center">
  Hình nền động và widget trên màn hình nền cho Windows, viết bằng Rust.<br />
  Nó phát các cảnh Wallpaper Engine bạn đã có. Miễn phí và mã nguồn mở.
</p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="docs/assets/button-windows.svg" alt="Tải xuống cho Windows" height="46" /></a>
  &nbsp;
  <a href="#linux-experimental"><img src="docs/assets/button-linux.svg" alt="Tải cho Linux, bản thử nghiệm" height="46" /></a>
</p>

<p align="center">
  <a href="https://github.com/aliumutidiz/frame-rust/releases/latest"><img src="https://img.shields.io/github/v/release/aliumutidiz/frame-rust?style=flat&amp;logo=github&amp;logoColor=ffffff&amp;label=release&amp;labelColor=20242b&amp;color=c84b14" alt="Bản phát hành mới nhất" height="26" /></a>&nbsp;
  <a href="https://github.com/aliumutidiz/frame-rust/releases"><img src="https://img.shields.io/github/downloads/aliumutidiz/frame-rust/total?style=flat&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSIjZmZmZmZmIiBzdHJva2Utd2lkdGg9IjIuNCIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIiBzdHJva2UtbGluZWpvaW49InJvdW5kIj48cGF0aCBkPSJNMTIgM3YxMm0wIDBsLTUtNW01IDVsNS01TTQgMjBoMTYiLz48L3N2Zz4%3D&amp;label=downloads&amp;labelColor=20242b&amp;color=15803d" alt="Tổng lượt tải xuống" height="26" /></a>&nbsp;
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--only-1d4ed8?style=flat&amp;logo=opensourceinitiative&amp;logoColor=ffffff&amp;labelColor=20242b" alt="Giấy phép: GPL-3.0-only" height="26" /></a>&nbsp;
  <a href="https://rustyard.store/apps/frame-rust/"><img src="https://rustyard.store/badge.svg" alt="Có mặt trên Rustyard" height="26" /></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/426431?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-426431" target="_blank" rel="noopener noreferrer">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/426431/daily?language=Rust&amp;theme=dark" />
      <img src="https://trendshift.io/api/badge/trendshift/repositories/426431/daily?language=Rust" alt="frame-rust trên Trendshift: kho Rust của ngày" width="250" height="55" />
    </picture>
  </a>
</p>

Mọi thứ trong ảnh trên đều do frame-rust vẽ: các cảnh, mưa trên cửa sổ quán cà phê và các widget phía trên. Đồng hồ kính làm mờ khu rừng thật sự ở phía sau nó.

## Hình nền của bạn

Nếu bạn dùng Wallpaper Engine, các mục bạn đã đăng ký trên Steam đã có sẵn trong thư viện khi mở ứng dụng. Các cảnh giữ nguyên hạt, rối, mô hình 3D, script và âm thanh. Nếu không, video, ảnh, trang web, mô hình Live2D và thậm chí cả chương trình hoàn chỉnh vẫn chạy được mà không cần nó, và mục Khám phá tìm hình nền miễn phí trên Wallhaven, NASA, Wikimedia Commons và MotionBGs.

<p align="center">
  <img src="docs/assets/library.webp" alt="Thư viện, với một hình nền được chọn và các cài đặt của nó bên cạnh" width="100%" />
</p>

Bạn có thể thử một hình nền trên màn hình nền thật trước khi giữ lại; sau một phút nó tự quay về hình nền cũ. Mỗi màn hình có thể có hình nền riêng, hoặc một hình nền trải dài qua tất cả. Danh sách phát đổi hình nền theo hẹn giờ hoặc theo thời điểm trong ngày, và tính năng Bảo vệ OLED chuyển sang hình nền tiếp theo trước khi bất kỳ hình nền nào hiển thị quá lâu. Khi nhạc phát, hình nền có thể trở thành đĩa nhạc đang quay.

Muốn giữ cảnh yêu thích phía sau bài hát? Trong **Âm nhạc → Giao diện → Nền**, chọn một cảnh Wallpaper Engine từ thư viện của bạn. Cảnh giữ im lặng trong khi ảnh bìa album, thông tin bài hát và trình trực quan hóa hiện phía trên nó. [Cách dùng cảnh trong Âm nhạc](docs/music/README.vi.md).

## Màn hình nền của bạn

Có 119 widget: đồng hồ, thời tiết, trình phát nhạc, lịch và chỉ số hệ thống. Chúng được vẽ theo những vật thật, nên đồng hồ phi công, hóa đơn quầy thu ngân và biển neon có thể treo trên cùng một bức tường.

<p align="center">
  <img src="docs/assets/widgets.webp" alt="Mười bảy widget trên sa mạc ban đêm: đồng hồ phi công, máy quay đĩa, đồng hồ nixie, lịch xé tờ, biển phố tráng men, băng cassette, hòn đảo pixel lơ lửng, hóa đơn và nhiều thứ nữa" width="100%" />
</p>

Di chuyển chúng trên ảnh chụp màn hình nền của bạn, đổi màu sắc và phông chữ, hoặc tự viết một widget: một widget là một thư mục với [một tệp JSON](docs/widgets/FORMAT.vi.md), và lưu tệp sẽ cập nhật màn hình nền. Hiện widget chỉ có trên Windows.

## Rồi nó lùi lại nhường chỗ

Một hình nền không nên khiến bạn mất một ván game hay một giờ pin. Nó tạm dừng khi cửa sổ toàn màn hình hoặc phóng to tối đa che phủ nó, khi bật tiết kiệm pin và trên màn hình khóa. Đóng cửa sổ giải phóng toàn bộ giao diện.

| Đang chạy, trên laptop 1080p | Đang dùng | Đã cam kết |
| :--- | ---: | ---: |
| Ứng dụng, đã đóng xuống khay hệ thống | dưới 1 MB | 5 MB |
| Một ảnh | 12 MB | 151 MB |
| Mười widget, với đồng hồ, thời tiết và âm thanh của chúng | 18 MB | 26 MB |
| [In The Early Morning Forest](https://steamcommunity.com/sharedfiles/filedetails/?id=1959836574), một cảnh với 11 hệ hạt | 29 MB | 153 MB |
| [Stray Feline](https://steamcommunity.com/sharedfiles/filedetails/?id=3085606089), chú mèo phía trên | 36 MB | 284 MB |
| [Lofi Cafe](https://steamcommunity.com/sharedfiles/filedetails/?id=2370927443), quán cà phê phía trên, 55 lớp | 134 MB | 474 MB |

Đang dùng là cột bộ nhớ của Task Manager. Đã cam kết là mọi thứ ứng dụng đã dành riêng, kể cả phần đã trả lại cho Windows lúc này. Windows 11, 30 FPS, ngày 28 tháng 12 năm 2026; bộ nhớ đồ họa tính thêm ngoài các số này. [Cách đo và các số liệu cũ hơn](docs/PERFORMANCE.md).

Không cần tài khoản, không telemetry và không tốn đồng nào.

## Tải xuống

### Windows

Windows 10 hoặc 11. Từ [bản phát hành mới nhất](https://github.com/aliumutidiz/frame-rust/releases/latest) lấy trình cài đặt, `frame-rust-*-win64-setup.msi`, hoặc bản portable `.zip`.

Ký mã miễn phí cho các bản phát hành Windows chính thức được cung cấp bởi [SignPath.io](https://signpath.io), chứng chỉ bởi [SignPath Foundation](https://signpath.org); xem [chính sách ký mã](CODE_SIGNING_POLICY.md) để biết vai trò trong đội và quyền riêng tư. Phiên bản 3.7.0 trở về trước chưa được ký: SmartScreen có thể hỏi trước lần khởi động đầu tiên, và thỉnh thoảng phần mềm diệt virus gắn cờ nhầm một bản phát hành mới. GitHub build mọi tệp từ kho này, và bạn có thể kiểm tra tệp của mình có phải một trong số đó không:

```powershell
gh attestation verify <tệp bạn đã tải xuống> --repo aliumutidiz/frame-rust
```

<a id="linux"></a><a id="linux-experimental"></a>

### Linux (thử nghiệm)

Mới hơn bản Windows, và hãy chờ đợi những chỗ chưa trau chuốt. Nó được kiểm thử chủ yếu trên Ubuntu 26.04 với GNOME 50, và cũng chạy trên KDE Plasma 6, Arch và Hyprland. Các bản phát hành có gói `.deb`, `.rpm` cho Fedora và gói Arch; [hướng dẫn Linux](docs/linux/USER_GUIDE.vi.md) có các bước cho từng môi trường desktop và những gì chưa chạy được ở đó.

Trên Fedora, cài tệp `.rpm` đã tải xuống, đăng xuất rồi đăng nhập lại, sau đó bật tiện ích mở rộng GNOME (chỉ GNOME):

```sh
sudo dnf5 install ./frame-rust-<version>-1.fc44.x86_64.rpm
gnome-extensions enable frame-rust@zamiul-rashid.github.io
```

Không có kho gói, nên không có cập nhật tự động: [cài tệp mới hơn](docs/linux/USER_GUIDE.vi.md#fedora) theo cùng cách. Gỡ bỏ bằng `sudo dnf5 remove frame-rust`.

### macOS

[@ExorTek](https://github.com/ExorTek) duy trì một bản port cho Apple Silicon tại [frame-rust-for-mac](https://github.com/ExorTek/frame-rust-for-mac).

### Tôi có cần Wallpaper Engine không?

Chỉ cần cho các cảnh của nó và Steam Workshop: shader có sẵn của chúng và các mục bạn đã đăng ký được đọc từ bản cài đặt của chính bạn. Mọi thứ khác chạy được mà không cần nó. YouTube cần [`yt-dlp`](https://github.com/yt-dlp/yt-dlp).

<details>
<summary>Chi tiết những gì nó phát được</summary>

| Loại | Những gì chạy được |
| --- | --- |
| **Cảnh (2D và 3D)** | Tài nguyên `.pkg`, `.tex` và `.mdl` của Wallpaper Engine: hiệu ứng, hạt, biến dạng rối (puppet warp), mô hình 3D, SceneScript, âm thanh, phản ứng theo âm thanh, thông tin phương tiện và preset Workshop |
| **Video và ảnh** | `MP4`, `MKV`, `WebM`, `MOV`, `AVI`, `GIF`, `PNG`, `JPG`, `WebP`, giải mã bằng phần cứng |
| **Web** | Hình nền HTML/JS với API web của Wallpaper Engine: thuộc tính, phổ âm thanh, siêu dữ liệu phương tiện, giới hạn FPS |
| **Live2D** | Cubism 3, 4 và 5 (`.model3.json`, `.zip`, `.7z`) với vật lý, chớp mắt, chuyển động khi chờ, theo dõi con trỏ và vùng chạm |
| **Ứng dụng** | Bất kỳ tệp `.exe` Windows nào, nhúng phía sau các biểu tượng và đóng sạch cùng ứng dụng (chỉ Windows) |
| **YouTube** | Phát trực tuyến hoặc tải xuống qua [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) của chính bạn |

</details>

## Hạn chế đã biết

Không phải cảnh nào cũng trông y hệt như trong Wallpaper Engine. Một số hiệu ứng, shader tùy chỉnh và trường hợp chiếu sáng khác đi, và bóng đổ 3D cùng che khuất môi trường (ambient occlusion) được đơn giản hóa. Live2D nghĩa là Cubism 3 đến 5. Nếu một hình nền trông sai, [mở một issue](https://github.com/aliumutidiz/frame-rust/issues) kèm ID Workshop của nó và ảnh chụp màn hình; hầu hết các bản sửa bắt đầu theo cách đó.

Giao diện nói tiếng Anh, tiếng Thổ Nhĩ Kỳ, tiếng Tây Ban Nha, tiếng Pháp, tiếng Việt, tiếng Ả Rập, tiếng Ba Tư, tiếng Nga và tiếng Trung giản thể.

## Những người đứng sau nó

Một phần lớn trong này đến từ những người gửi pull request hoặc báo cáo lỗi cẩn thận. Nếu bạn muốn là một trong số họ, bắt đầu với [CONTRIBUTING.md](CONTRIBUTING.md) và [cách build nó](docs/BUILDING.vi.md).

<a href="https://github.com/aliumutidiz/frame-rust/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=aliumutidiz/frame-rust" alt="Những người đóng góp cho frame-rust" />
</a>

<a href="https://www.star-history.com/?repos=aliumutidiz%2Fframe-rust&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&theme=dark&legend=top-left" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
   <img alt="Biểu đồ lịch sử gắn sao" src="https://api.star-history.com/chart?repos=aliumutidiz/frame-rust&type=date&legend=top-left" />
 </picture>
</a>

## Các hình nền trong ảnh

Tác phẩm thuộc về tác giả của chúng trên Steam Workshop. Nó ở đây chỉ để cho thấy ứng dụng phát gì; không hình nền nào là một phần của kho này hay của các bản phát hành. Nếu một trong số này là của bạn và bạn không muốn nó ở đây, mở một issue và nó sẽ bị gỡ bỏ.

[Enchanted Forest](https://steamcommunity.com/sharedfiles/filedetails/?id=3020594952) · [Lofi Cafe](https://steamcommunity.com/sharedfiles/filedetails/?id=2370927443) · [Red flowers](https://steamcommunity.com/sharedfiles/filedetails/?id=3220033627) · [Teleférico](https://steamcommunity.com/sharedfiles/filedetails/?id=3852890802) · [Moonlight](https://steamcommunity.com/sharedfiles/filedetails/?id=3293156956) · [Stray Feline](https://steamcommunity.com/sharedfiles/filedetails/?id=3085606089) · [Desert at night](https://steamcommunity.com/sharedfiles/filedetails/?id=1960765686) · ảnh bìa được cắt từ [biển đêm này](https://steamcommunity.com/sharedfiles/filedetails/?id=3856530293)

## Giấy phép và tuyên bố miễn trừ

- Được cấp phép theo [GNU General Public License v3.0 (`GPL-3.0-only`)](LICENSE). Các bản phát hành tới `v2.5.0` được cấp phép kép `MIT OR Apache-2.0`; các thông báo đó được giữ trong [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt).
- Trình phân tích tệp và dịch shader được viết từ đầu dựa trên [ghi chú định dạng](docs/formats/) độc lập. Không tài nguyên hay shader nào của Wallpaper Engine và không tệp nhị phân SDK Live2D Cubism nào được đóng kèm.
- `frame-rust` là một dự án độc lập, không liên kết với hay được chứng thực bởi Wallpaper Engine, Steam, Valve hoặc Live2D Inc.
