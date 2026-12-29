# frame-rust trên Linux: hướng dẫn người dùng

frame-rust hiển thị hình nền động (video, hình ảnh, trang web, cảnh và mô hình Live2D) phía sau
các cửa sổ và biểu tượng trên màn hình nền của bạn. Hỗ trợ Linux đang ở giai đoạn thử nghiệm.

Nếu có gì không hoạt động, xem [Xử lý sự cố](TROUBLESHOOTING.vi.md). Để tự làm hình nền,
xem [Tự làm hình nền](MAKE_WALLPAPERS.vi.md).

## Bạn cần gì

- Máy tính Intel hoặc AMD 64-bit (x86_64).
- Môi trường desktop Wayland, chẳng hạn GNOME hoặc Hyprland.
- Driver đồ họa có hỗ trợ Vulkan.

| Hệ thống | Trạng thái |
|---|---|
| Ubuntu 26.04, GNOME 50 | Hệ thống chính được kiểm thử. |
| Ubuntu 26.10, GNOME 51 | Đã qua kiểm thử trong máy ảo không có card đồ họa thật. |
| GNOME 46 | Phiên bản thấp nhất được hỗ trợ. Nó có [giới hạn bổ sung](GNOME.vi.md#giới-hạn-đã-biết). Gói trên trang phát hành cài được trên Ubuntu 24.04; gói bạn tự dựng trên 26.04 thì không. |
| GNOME 47, 48, 49 | Tiện ích mở rộng chấp nhận, chưa được kiểm thử. |
| KDE Plasma 6, Wayland | [Plugin hình nền Frame](#kde-plasma-6) thử nghiệm. |
| Arch Linux, Hyprland | Hỗ trợ layer-shell gốc thử nghiệm. |
| Fedora 44, GNOME 50.7, Wayland | Gói cài được, ứng dụng khởi động, hình nền phát được và tiện ích mở rộng đi kèm gói đang hoạt động. KDE Plasma, tải xuống từ YouTube, khởi động khi đăng nhập và gỡ cài đặt chưa được kiểm thử ở đó. |

Các cấu hình nhiều màn hình chỉ được kiểm thử với màn hình ảo, không phải màn hình thật.

## Cài đặt

### Arch Linux

Tải `frame-rust-git-*-x86_64.pkg.tar.zst` và `SHA256SUMS-arch.txt` từ cùng một
[bản phát hành trên GitHub](https://github.com/aliumutidiz/frame-rust/releases) vào một thư mục trống.
Trên hệ thống Arch đã cập nhật, mở terminal trong thư mục đó và chạy lệnh sau.

```sh
sha256sum -c SHA256SUMS-arch.txt && sudo pacman -U ./frame-rust-git-*-x86_64.pkg.tar.zst
```

Nếu bản phát hành không đính kèm gói Arch, dùng [công thức gói Arch](../../linux/packaging/arch/README.md)
để tự dựng trên máy. Gói cài trình quản lý và tiến trình xử lý hình nền cùng các phụ thuộc khi chạy của chúng.
Mở **frame-rust** từ menu ứng dụng hoặc chạy `frame-rust` trong terminal.
Người dùng GNOME làm theo phần thiết lập tiện ích mở rộng bên dưới.

### Fedora

Tải `frame-rust-<version>-1.fc44.x86_64.rpm` và `SHA256SUMS-fedora.txt` từ cùng một
[bản phát hành trên GitHub](https://github.com/aliumutidiz/frame-rust/releases) vào một thư mục trống.
Nếu bản phát hành không đính kèm gói Fedora, [tự dựng](../linux.md#packaging).
Gói được dựng trên Fedora 44 và việc cài đặt được kiểm thử trên Fedora 44 và 45.
Mở terminal trong thư mục đó và chạy lệnh sau.

```sh
sha256sum -c SHA256SUMS-fedora.txt && sudo dnf5 install ./frame-rust-*.x86_64.rpm
```

Trên GNOME, **đăng xuất rồi đăng nhập lại**, sau đó bật tiện ích mở rộng:

```sh
gnome-extensions enable frame-rust@zamiul-rashid.github.io
```

Một bản sao tiện ích mở rộng trong `~/.local/share/gnome-shell/extensions`, chẳng hạn bản cài thủ công
từ một bản sao mã nguồn, sẽ được ưu tiên hơn bản đi kèm gói. Xem
[cách gỡ nó](GNOME.vi.md#gỡ-cài-đặt).

Không có kho gói, nên không có cập nhật tự động. Để cập nhật, cài tệp mới hơn
bằng cùng lệnh `sudo dnf5 install`.

Codec video, với giải mã bằng phần mềm và chỉ dùng kho của chính Fedora: VP9, AV1 và H.264 8-bit
(qua gói `openh264` của Cisco) phát được; H.264 10-bit và HEVC thì không. Các gói của RPM Fusion là
cách thường dùng để có thêm codec; chúng tôi chưa kiểm thử chúng.

### Debian và Ubuntu

Tải tệp `frame-rust_<version>_amd64.deb` từ [trang phát hành](https://github.com/aliumutidiz/frame-rust/releases) của dự án,
hoặc [tự dựng](../linux.md#packaging).

1. Đặt tệp `.deb` vào thư mục **Downloads** của bạn.
2. Mở Terminal: nhấn phím **Super** (phím Windows), gõ `terminal`, nhấn **Enter**.
3. Gõ hai dòng này, nhấn **Enter** sau mỗi dòng. Gõ mật khẩu khi được hỏi (không có gì
   hiện lên trong lúc bạn gõ).

   ```sh
   cd ~/Downloads
   sudo apt install ./frame-rust_*_amd64.deb
   ```

4. **Đăng xuất rồi đăng nhập lại.** Việc này cần làm một lần, sau lần cài đầu tiên. GNOME chỉ tìm thấy
   tiện ích mở rộng mới khi bạn đăng nhập.

## Lần khởi động đầu tiên và tiện ích mở rộng GNOME

Hyprland dùng layer-shell và bỏ qua bước thiết lập tiện ích mở rộng. GNOME cần một tiện ích mở rộng nhỏ, được cài
cùng gói, để giữ hình nền phía sau các cửa sổ của bạn. Nó đang tắt cho tới khi bạn bật lên.

1. Nhấn **Super**, gõ `frame-rust` và mở nó.
2. Trên GNOME, sau lần cài đầu tiên tiện ích mở rộng đã được cài nhưng vẫn tắt. Ứng dụng hiện thông báo
   **Tiện ích mở rộng GNOME của frame-rust đang bị tắt.** Nhấn **Bật** trong thông báo đó. Hình nền
   không hiện cho tới khi bạn làm vậy.
3. Cửa sổ **Thiết lập ban đầu** mở ra. Nó có ba bước:
   - **Chất lượng**: một thiết lập sẵn từ Thấp đến Ultra. Cao (30 khung hình mỗi giây) là mặc định.
   - **Nguồn điện**: khi nào tạm dừng, đóng cửa sổ thì làm gì, và **Khởi động khi đăng nhập**.
   - **Thư viện**: tóm tắt những gì đã tìm thấy.
4. Nhấn **Hoàn tất**, hoặc **Bỏ qua** ở bất kỳ bước nào.

Bạn có thể chạy lại bằng **Cài đặt**, rồi **Chạy trình hướng dẫn thiết lập**.

Bạn cũng có thể bật tiện ích mở rộng từ Terminal:

```sh
gnome-extensions enable frame-rust@zamiul-rashid.github.io
```

## KDE Plasma 6

Plasma vẽ biểu tượng trên màn hình nền và widget trong cùng cửa sổ với hình nền. Frame dùng một
plugin hình nền của Plasma để biểu tượng vẫn hiện và Plasma xử lý các cú nhấp trên màn hình nền.

1. Cài mô-đun QML Qt 6 Wayland Compositor bao gồm XdgShell. Trên các hệ thống dựa trên Debian
   gói là `qml6-module-qtwayland-compositor`. Trên Arch cài `qt6-wayland`, trên Fedora
   `qt6-qtwayland`.
   ```sh
   # Debian and Ubuntu
   sudo apt install qml6-module-qtwayland-compositor
   # Arch
   sudo pacman -S qt6-wayland
   # Fedora
   sudo dnf5 install qt6-qtwayland
   ```
2. Các gói Debian, Fedora và Arch đã bao gồm plugin Frame. Với bản dựng từ mã nguồn, chạy lệnh này trong
   thư mục gốc của kho mã:
   ```sh
   kpackagetool6 --type Plasma/Wallpaper --install linux/plasma/io.github.frame_rust.wallpaper
   ```

3. Nhấp chuột phải vào mỗi màn hình nền bạn muốn dùng, mở cài đặt **Desktop and Wallpaper**, chọn
   **Frame** làm loại hình nền và áp dụng. Nhấn **Open Frame** để chọn hình nền.
   Nút này dùng mục menu ứng dụng Frame đã cài. Nếu bạn chỉ cài
   plugin từ mã nguồn, hãy mở `frame-ui` từ thư mục dựng của bạn thay vào đó.
4. Để chuyển lại, chọn loại hình nền trước đó của bạn trong Plasma. Khởi động lại tiến trình xử lý hình nền
   nếu bạn khởi động lại Plasma hoặc chọn lại Frame.

Plugin dùng một màn hình Wayland riêng. Nếu nó không khả dụng, tiến trình xử lý sẽ dừng trước khi
tạo bất kỳ cửa sổ nào.

Khi bật **Chuyển đổi mượt** trong cài đặt của Frame, plugin Plasma giữ
khung hình cuối của hình nền trước trong lúc hình nền mới mờ dần hiện lên trong 700 ms. Mỗi
màn hình chuyển độc lập. Dùng plugin từ cùng bản dựng với ứng dụng.
Plugin cũ hơn vẫn chuyển ngay lập tức.

Di chuột qua là tính năng thử nghiệm. Hình nền web và cảnh có thể theo con trỏ trên phần
màn hình nền lộ ra. Plasma giữ lại nhấp chuột, kéo và cuộn. Hỗ trợ di chuột phụ thuộc vào
phiên bản Plasma và bố cục màn hình nền. Một số hình nền giữ vị trí con trỏ cuối cùng của chúng
khi bạn chuyển sang màn hình khác.

Khi Plasma chỉ chấp nhận bộ đệm bộ nhớ dùng chung, hình nền video có thể kết xuất trên GPU
với Mesa surfaceless EGL và OpenGL 4.5. Frame sao chép các khung hình đã hoàn thiện vào bộ nhớ dùng chung
cho Plasma. Nếu thiết lập GPU thất bại, Frame ghi cảnh báo và dùng đường EGL Wayland thông thường,
điều này có thể làm tăng mức dùng CPU. Hình nền cảnh Vulkan vẫn có thể cần
driver Vulkan phần mềm của Mesa (lavapipe).

## Cửa sổ

- Các thẻ: **Đã cài đặt** (thư viện của bạn), **Khám phá** (tìm hình nền trực tuyến), **Yêu thích**,
  **Âm nhạc** và **YouTube**. Ở bên phải: **Nhập**, **Màn hình** và **Cài đặt**.
- Các nút ở trên cùng: Tạm dừng hoặc Tiếp tục, Tắt tiếng hoặc Bật tiếng, Tải lại và Hình nền tiếp theo.
- Ô bên cạnh chúng cho thấy cái gì đang phát, hoặc **Lỗi tiến trình xử lý** nếu một hình nền bị lỗi.

Hầu hết thay đổi trên trang **Cài đặt** chỉ có hiệu lực sau khi bạn nhấn **Lưu & Áp dụng**.
**Khởi động khi đăng nhập** và danh sách phát đang hoạt động được lưu ngay.

## Thêm hình nền

Nút **Nhập** có bốn lựa chọn.

| Lựa chọn | Nó làm gì | Sao chép tệp? |
|---|---|---|
| **Duyệt thư mục…** | Hiển thị nội dung trong một thư mục. Bạn đánh dấu những mục bạn muốn. | Không |
| **Nhập tệp hoặc tệp nén…** | Thêm một tệp. Tệp nén `.zip` hoặc `.7z` được giải nén. | Chỉ tệp nén (bản sao đã giải nén) |
| **Nhập thư mục…** | Thêm một thư mục hình nền. Nếu thư mục chứa nhiều hình nền, nó sẽ được liên kết thay vào đó. | Không |
| **Liên kết thư mục thư viện…** | Thêm cả một thư mục vào thư viện và xem lại nó mỗi lần quét lại. | Không |

Vì hầu hết lựa chọn không sao chép, một hình nền sẽ biến mất khỏi thư viện nếu bạn di chuyển hoặc xóa
tệp của nó.

### Duyệt thư mục

1. Nhấn **Nhập**, rồi **Duyệt thư mục…** và chọn một thư mục. Khi thư viện trống bạn
   cũng có thể nhấn **Thêm hình nền**.
2. Nhấp vào một ô để xem bản xem trước ở bên phải. Video phát không có tiếng.
3. Đánh dấu các ô bạn muốn: nhấp vào ô đánh dấu, nhấp đúp vào ô, hoặc nhấn **Space**.
   **Chọn tất cả** và **Bỏ chọn tất cả** ở trên cùng.
4. Nhấn **Thêm … vào thư viện**.

Phím: các phím mũi tên di chuyển, **Enter** thêm các mục đã đánh dấu, **Esc** đóng. Các mục được đánh dấu **Trong
thư viện** là đã được thêm rồi. Chương trình không bao giờ được liệt kê. Bộ chọn tìm sâu tới 8 cấp thư mục
và liệt kê tới 2000 hình nền. Video trên 256 MB không có bản xem trước chuyển động nhưng vẫn thêm được.

### Chọn hay liên kết?

- **Duyệt thư mục** thêm đúng những gì bạn đã đánh dấu. Tệp bạn đặt vào thư mục đó sau này không xuất hiện.
- **Liên kết thư mục thư viện** thêm mọi thứ trong thư mục, và tệp mới xuất hiện sau khi bạn nhấn
  nút quét lại bên cạnh các nút kích thước hình thu nhỏ (hoặc khởi động lại ứng dụng). Nó tìm video,
  hình ảnh và GIF trực tiếp trong thư mục và sâu xuống một cấp thư mục, cùng các thư mục hình nền
  chứa tệp `project.json`. Các tệp lẻ khác, chẳng hạn một tệp `.html` đơn lẻ, không được liệt kê.

Để hủy liên kết một thư mục: **Cài đặt**, **Thư viện & Hệ thống**, **Thư mục thư viện bổ sung**, gỡ nó,
rồi **Lưu & Áp dụng**.

### Kéo và thả

Kéo tệp hoặc thư mục thả lên cửa sổ. Một tệp được nhập ngay. Một thư mục, hoặc nhiều tệp,
mở bộ chọn Duyệt thư mục. Tệp nén được giải nén.

Các loại tệp nào hoạt động được liệt kê trong [Tự làm hình nền](MAKE_WALLPAPERS.vi.md#tệp-được-hỗ-trợ).

## Khám phá

Thẻ **Khám phá** có các nguồn này. Tất cả đều cần kết nối internet.

| Nguồn | Bạn nhận được gì | Điều khoản ứng dụng hiển thị |
|---|---|---|
| **Steam Workshop** | Các mục của Wallpaper Engine. **Đăng ký trong Steam** mở ứng dụng Steam của bạn. Cần Wallpaper Engine trên Steam. | Do từng người sáng tạo đặt |
| **Wallhaven** | Hình ảnh tĩnh | Sử dụng cá nhân |
| **NASA Live** | Video không gian và Trái Đất | Phạm vi công cộng |
| **Wikimedia** | Video lặp | CC0, phạm vi công cộng hoặc CC-BY (bao gồm CC-BY-SA) |
| **MotionBGs** | Hình nền động | Sử dụng cá nhân |
| **Wallsflow** | Hình nền động, **chỉ duyệt** | Sử dụng cá nhân |
| **Danh mục miễn phí** | Hình nền web nhỏ đi kèm ứng dụng | MIT |

Danh sách kéo dài khi bạn cuộn; không có nút trang. Thanh trên cùng cho biết có bao nhiêu mục được
hiển thị. Nếu một trang tiếp theo không tải được, nhấn **Thử lại** ở cuối danh sách; những gì
đã có ở đó vẫn còn.

**Tải xuống & áp dụng** lưu hình nền vào thư viện của bạn và hiển thị nó. Trên **Wallsflow**, nhấn
**Mở trên Wallsflow**, tải tệp trong trình duyệt của bạn, rồi thêm nó bằng **Nhập**.

frame-rust tìm Steam trong các thư mục thông thường và Flatpak quen thuộc. Nếu không tìm thấy Wallpaper Engine,
đặt **Cài đặt**, **Thư viện & Hệ thống**, **Thư mục tài nguyên Wallpaper Engine**.

### YouTube

Thẻ **YouTube** tải xuống hoặc phát trực tuyến một video bằng chương trình riêng `yt-dlp`. YouTube
thay đổi thường xuyên, và một bản `yt-dlp` cũ có thể lỗi. Thẻ này ít được kiểm thử trên Linux.

## Chọn hình nền

1. Mở **Đã cài đặt** và nhấp vào một hình nền. Một khung mở ra ở bên phải.
2. Trong **Màn hình**, chọn **Mọi màn hình** hoặc một màn hình (chẳng hạn **Màn hình 1 (Chính)**).
3. Nhấn **Áp dụng hình nền**. Nhấp đúp vào một ô cũng làm vậy.

**Dừng** gỡ hình nền.

- Chọn **một màn hình** giữ nguyên các màn hình còn lại như trước.
- Chọn **Mọi màn hình** thay thế mọi lựa chọn theo từng màn hình và phủ mọi màn hình đang kết nối,
  bất kể **Màn hình mặc định** được đặt thế nào.

Khung này còn có, tùy hình nền: **Âm thanh hình nền** và **Âm lượng**,
**Căn chỉnh**, **Tốc độ phát**, **Màu sắc & tông màu** (độ bão hòa, sắc độ, độ sáng, độ tương phản và gamma
cho hình nền cảnh, video và web), **Danh sách phát**, và **Thuộc tính** riêng của hình nền. Một thuộc tính đã thay đổi
được lưu và hiển thị ngay; **Đặt lại** đưa các giá trị gốc trở lại.

Nhấp chuột phải vào một hình nền để thêm nó vào **Yêu thích** hoặc một danh sách phát, mở thư mục của nó, hoặc gỡ nó.
**Gỡ khỏi thư viện** chỉ quên một mục đã nhập. **Xóa khỏi ổ đĩa** xuất hiện với hình nền đã tải xuống
và Danh mục miễn phí, và với hình nền Workshop trong một bản sao ngoài Steam. Nó xóa
các tệp vĩnh viễn. Hình nền trong thư viện Steam thật được để cho Steam: **Ẩn khỏi thư viện** đưa
chúng và các mục từ thư mục đã liên kết ra khỏi danh sách, và **Cài đặt**, **Hình nền đã ẩn**,
**Khôi phục tất cả** đưa chúng trở lại. Nút thùng rác trong khung làm việc nào trong ba việc trên phù hợp.

## Thử trên màn hình

Để xem một hình nền trên màn hình nền của bạn trước khi giữ nó, nhấp vào nó và nhấn **Thử trên màn hình** trong
khung. Nó phát trên màn hình được chọn trong **Màn hình**, và không có gì được lưu.

Một thanh ở dưới cùng hiển thị **Đang thử**, tên và đếm ngược:

- **Giữ lại** lưu nó, đúng như **Áp dụng hình nền** sẽ làm.
- **Quay lại** khôi phục những gì đã có trước đó trên mọi màn hình, kể cả hình nền đang tạm dừng.
- Nếu không có phản hồi trong 60 giây nó tự quay lại, kể cả khi cửa sổ đã đóng.

Nó hoạt động với hình nền đã cài đặt và với **MotionBGs**, **Wallhaven**, **NASA Live**,
**Wikimedia** và **Danh mục miễn phí**. Một mục Khám phá được tải xuống một thư mục tạm trước;
**Huỷ** trong thanh dừng việc tải xuống. **Quay lại** xóa các tệp, và **Giữ lại** di chuyển chúng
vào thư viện của bạn. Các mục Steam Workshop phải được cài đặt trước, và **Wallsflow** không có
**Thử trên màn hình** vì trang web chỉ cho ứng dụng một đoạn xem trước ngắn.

Trong lúc bạn đang thử một hình nền:

- Áp dụng một hình nền khác hoặc nhấn hình nền tiếp theo kết thúc việc thử và làm điều bạn yêu cầu.
  **Dừng** gỡ mọi hình nền như thường lệ.
- Cắm hoặc rút một màn hình kết thúc việc thử và quay lại.
- Xoay vòng danh sách phát chờ.
- Nếu bạn thoát hoặc ứng dụng gặp sự cố, lần khởi động sau hiển thị hình nền đã lưu của bạn.

## Hình nền âm nhạc

Thẻ **Âm nhạc** có một hình nền hiển thị bài hát, ảnh bìa và tiến trình của trình phát nhạc của bạn,
kèm một trình trực quan hóa. Nhấn **Áp dụng lên màn hình nền** để dùng nó trên màn hình mặc định.

- Trình phát được tìm qua MPRIS, giao diện phương tiện chuẩn của Linux. **Bộ lọc ứng dụng** giới hạn nó
  ở **Spotify** hoặc **Apple Music**, và **Bỏ qua trình duyệt web** bỏ qua các thẻ trình duyệt.
- **Trình trực quan hóa âm thanh** chuyển động theo âm thanh hệ thống. Tắt dùng ít điện nhất.
- Thay đổi trên trang này được lưu và hiển thị ngay.

## Trang Màn hình

- Hình ở trên cùng cho thấy các màn hình của bạn ở đâu. Nhấp vào một màn hình để chọn hình nền của nó.
- **Theo từng màn hình**: mỗi màn hình có thể có hình nền riêng.
- **Nhân bản**: hình nền hiện tại lên mọi màn hình. Các lựa chọn riêng theo từng màn hình của bạn bị
  quên.
- **Màn hình mặc định** là nơi hình nền đi tới khi bạn không chọn, ví dụ một hình nền bạn
  tải xuống và áp dụng ngay. **Mọi màn hình** và **Nhân bản** luôn phủ mọi màn hình.
- **Sắp xếp màn hình…** mở cài đặt màn hình của GNOME. Di chuyển, xoay hoặc thay tỷ lệ các màn hình của bạn
  ở đó; frame-rust sẽ theo.
- **Làm mới** đọc lại danh sách màn hình.

Kéo dài một hình nền trên nhiều màn hình không được hỗ trợ trên Linux.

### Màn hình dọc và màn hình khác kích thước

Mỗi màn hình nhận bản sao riêng ở kích thước riêng của nó, nên một màn hình dọc cạnh một màn hình ngang
hoạt động được. Một video rộng trên màn hình dọc bị cắt ở hai bên. Để tránh điều đó, cho màn hình dọc
hình nền dọc riêng của nó, hoặc đặt **Căn chỉnh** thành **Vừa toàn bộ (Fit)**, hiển thị
toàn bộ hình với các thanh trống.

Nếu màn hình bạn chọn làm mặc định không được kết nối, hình nền phủ các màn hình đang kết nối.

## Âm thanh

- **Cài đặt**, **Phát lại & Quy tắc**: **Âm lượng tổng**, **Tắt tiếng mọi hình nền** và **Tắt tiếng
  khi ứng dụng khác phát âm thanh**.
- Mỗi hình nền có công tắc **Âm thanh hình nền** và **Âm lượng** riêng trong khung bên phải.
- Nếu hai màn hình hiển thị cùng một hình nền, chỉ một màn hình phát tiếng của nó.
- Hình nền web có thể tắt tiếng, nhưng thanh trượt âm lượng của chúng không có tác dụng.

## Hình nền web tương tác trên desktop layer-shell

Mở **Cài đặt**, **Phát lại & Quy tắc** và bật **Hình nền web tương tác**, rồi
**Lưu & Áp dụng**. Điều này cho phép hình nền web nhận nhấp và kéo chuột trên các vùng lộ ra của
một desktop layer-shell chẳng hạn Hyprland. Các cửa sổ phía trên hình nền vẫn nhận đầu vào
riêng của chúng. Cài đặt này tắt theo mặc định, và GNOME giữ hành vi hiện có của nó.

Cho một lần chạy duy nhất, dùng `frame-tools run-web <path> --interactive` (hoặc
`frame-tools run-wallpaper <path> --interactive`). Dùng `--no-interactive` để ghi đè
cài đặt đã lưu cho một lần chạy duy nhất.

## Khi hình nền tạm dừng

Một hình nền đang tạm dừng dùng ít điện hơn nhiều. Thay đổi các mục này trong **Cài đặt**, **Phát lại & Quy tắc**.

| Quy tắc | Mặc định |
|---|---|
| Tạm dừng khi ứng dụng toàn màn hình (chỉ màn hình đó) | Bật |
| Tạm dừng khi cửa sổ được phóng to hết cỡ (chỉ màn hình đó) | Bật |
| Tạm dừng khi ở chế độ tiết kiệm pin (chỉ khi dùng pin) | Bật |
| Tạm dừng khi dùng pin | Tắt |
| Giải phóng bộ nhớ GPU khi tạm dừng | Tắt |

Nó cũng tạm dừng khi màn hình bị khóa. Một cửa sổ chỉ được tính là phóng to hết cỡ khi nó được phóng to
cả theo chiều ngang lẫn chiều dọc.

**Quy tắc ứng dụng** tác động trong lúc một chương trình ở phía trước: **Tạm dừng**, **Giữ chạy tiếp** hoặc **Tắt tiếng**.
Gõ tên chương trình không có `.exe`, ví dụ `firefox`, `obs` hoặc `vlc`.

## Danh sách phát và xoay vòng

Mở **Cài đặt**, **Danh sách phát & Phím tắt**.

1. Để tạo một danh sách phát, gõ một tên và nhấn **Tạo danh sách phát**.
2. Thêm hình nền bằng menu chuột phải hoặc ô **Danh sách phát** trong khung bên phải.
3. Chọn nó dưới **Nguồn xoay vòng đang hoạt động**.
4. Đặt **Tự động đổi hình nền** (mỗi 5, 15, 30 hoặc 60 phút) và nhấn **Lưu &
   Áp dụng**.

Khi không có danh sách phát đang hoạt động, xoay vòng dùng toàn bộ thư viện, hoặc chỉ mục yêu thích nếu **Chỉ mục yêu thích
khi không có danh sách phát nào đang hoạt động** đang bật. **Thứ tự ngẫu nhiên** bật theo mặc định.

Dưới **Danh sách phát theo từng màn hình**, hoặc trên trang **Màn hình**, mỗi màn hình có thể có danh sách phát
và khoảng thời gian riêng, hoặc không có (**Tắt (Thủ công)**). **Tiếp theo** chỉ chuyển màn hình đó. Một khi một màn hình có
danh sách phát riêng, mọi màn hình hiển thị hình nền riêng của nó; điều này không có tác dụng trong chế độ **Nhân bản**.

**Bảo vệ OLED** giữ một hình nền không ở lại lâu hơn thời gian bạn chọn, cả khi
xoay vòng tắt và qua các lần khởi động lại. Tắt các màn hình không phải OLED.

## Phím tắt

| Phím | Hành động |
|---|---|
| Ctrl + Alt + P | Tạm dừng hoặc tiếp tục |
| Ctrl + Alt + M | Tắt tiếng hoặc bật tiếng |
| Ctrl + Alt + N | Hình nền tiếp theo |

Các phím này hoạt động ở mọi nơi trên GNOME 48 trở lên. GNOME hỏi bạn một lần để xác nhận chúng.
**Huỷ** tắt **Bật phím tắt toàn cục**; bạn có thể bật lại bất cứ lúc nào trong
**Cài đặt**, **Danh sách phát & Phím tắt**. Trên GNOME 46 và 47
chúng không hoạt động, dù trang Cài đặt vẫn liệt kê chúng.

Bên trong cửa sổ ứng dụng: **/** tìm kiếm, **Space** tạm dừng, **Esc** đóng menu.

## Biểu tượng khay hệ thống

Biểu tượng nằm ở góc trên bên phải màn hình. Menu của nó có **Mở frame-rust**, **Tạm dừng**,
**Tắt tiếng**, **Hình nền tiếp theo**, **Tải lại** và **Thoát**. Ubuntu hiển thị nó qua tiện ích mở rộng AppIndicator
của nó, vốn bật theo mặc định.

Đóng cửa sổ giữ hình nền chạy (**Thu nhỏ xuống khay hệ thống khi đóng**). Không có
biểu tượng khay hệ thống, mở lại frame-rust để lấy cửa sổ trở lại. Để thoát: **Cài đặt**, **Thư viện &
Hệ thống**, **Thoát frame-rust**.

## Khởi động khi đăng nhập

Bật **Cài đặt**, **Thư viện & Hệ thống**, **Khởi động khi đăng nhập**. frame-rust sau đó khởi động ẩn trong
khay hệ thống và hiển thị hình nền đã lưu của bạn.

## Cập nhật

frame-rust không tự cập nhật trên Linux. Khi tìm thấy bản phát hành mới hơn, ứng dụng có thể mở
trang phát hành. Để cài một gói mới hơn:

1. Thoát frame-rust (biểu tượng khay hệ thống, **Thoát**).
2. Tải gói mới hơn và làm theo các lệnh cho bản phân phối của bạn trong [Cài đặt](#cài-đặt).
3. Trên GNOME, đăng xuất rồi đăng nhập lại để GNOME tải tiện ích mở rộng mới.

Bạn có thể tắt kiểm tra bằng **Tự động kiểm tra bản cập nhật**.

## Gỡ cài đặt

1. Tắt **Khởi động khi đăng nhập**, rồi thoát frame-rust.
2. Gỡ gói bằng lệnh cho bản phân phối của bạn.

   Arch Linux

   ```sh
   sudo pacman -R frame-rust-git
   ```

   Fedora

   ```sh
   sudo dnf5 remove frame-rust
   ```

   Debian và Ubuntu

   ```sh
   sudo apt remove frame-rust
   ```

3. Trên GNOME, đăng xuất rồi đăng nhập lại.

Các tệp riêng của bạn không bị gỡ. Các thư mục này còn lại (dấu `.` ở đầu ẩn chúng; nhấn
**Ctrl + H** trong ứng dụng Files để thấy chúng):

| Thư mục | Chứa |
|---|---|
| `~/.config/frame-rust` | Cài đặt |
| `~/.local/share/frame-rust` | Hình nền đã tải xuống, tệp nén đã giải nén, dữ liệu hình nền web |
| `~/.cache/frame-rust` | Hình thu nhỏ và dữ liệu tạm khác |
| `~/.local/state/frame-rust` | Tệp nhật ký |

Xóa chúng nếu bạn muốn không còn dấu vết. Xóa `~/.local/share/frame-rust` cũng xóa
hình nền bạn đã tải xuống trong ứng dụng.
