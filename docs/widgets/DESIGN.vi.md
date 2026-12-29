# Widget trên màn hình nền: thiết kế

Widget kiểu Rainmeter, vẽ native, không cần trình duyệt hay thiết bị GPU. Ban đầu chỉ có trên
Windows.

## Mục tiêu

1. Dùng ít tài nguyên: một widget đơn giản tốn vài MB và mức CPU không đo được. Dữ liệu chỉ được
   thu thập khi một widget đang hiển thị yêu cầu, và widget chỉ được vẽ lại khi thứ nó hiển thị
   thay đổi.
2. Ai cũng làm được: một widget là một thư mục chứa `widget.json`. Không cần viết code.
3. Mọi thứ đều được quản lý từ ứng dụng: thêm, đặt vị trí, đổi kích thước, cấu hình, khoá, xoá.

Đo bằng một nguyên mẫu đồng hồ dùng một lần (2026-12-27): 3.5 MB working set riêng và 0.1% của một
lõi với Direct2D; 82 MB đã commit và 3% của một lõi cho cùng chiếc đồng hồ đó với hạt qua trình kết
xuất cảnh. Vì vậy hạt và shader bị loại khỏi các widget mặc định.

## Tiến trình và crate

- `crates/widgets` (`frame-widgets`): định dạng, nguồn dữ liệu, vẽ, host trên màn hình nền.
- `frame-tools widgets`: chạy host, một tiến trình cho mọi widget. `frame-tools render-widget`
  vẽ một widget thành PNG (để soạn và kiểm thử).
- `frame-ui`: thẻ Widget. Nó sở hữu danh sách widget đang hiển thị và khởi động, dừng host.

## File

- Widget tích hợp sẵn: `crates/widgets/builtin/<id>/widget.json`, được biên dịch vào trong.
- Widget của người dùng: `%APPDATA%\frame-rust\widgets\<id>\widget.json` (cùng hình ảnh của nó).
- Widget đang hiển thị: `%APPDATA%\frame-rust\widgets.json`, do ứng dụng ghi.
- Vị trí trên màn hình: `%APPDATA%\frame-rust\widget-places.json`, do host ghi.

## Định dạng

```json
{
  "name": "Clock",
  "description": "Time and date",
  "category": "clock",
  "size": [280, 124],
  "settings": [
    { "key": "accent", "type": "color", "label": "Accent", "default": "#ffffff" }
  ],
  "elements": [
    { "type": "rect", "x": 0, "y": 0, "w": 280, "h": 124, "radius": 18, "fill": "#14161c8c" },
    { "type": "text", "x": 0, "y": 8, "w": 280, "h": 80, "text": "{time:HH:mm}", "size": 58,
      "weight": "light", "color": "{settings.accent}", "align": "center" }
  ]
}
```

Vị trí và kích thước là đơn vị thiết kế (96 DPI), được co giãn theo màn hình và theo lựa chọn kích
thước của người dùng. Mọi phần tử đều có thể xoay bằng `rotate` (độ, có thể ràng buộc) quanh `pivot`
(nếu không thì quanh tâm của nó), đó là cách kim của đồng hồ analog được vẽ.

**Các phần tử:** `rect`, `line`, `circle`, `text`, `matrix` (chữ chấm), `image`, `ring`, `bar`,
`graph`, `spectrum`, `calendar`, `button`.

**Các ràng buộc:** `{source.field}` hoặc `{source.field:format}` trong đoạn chữ, màu sắc
(`{settings.x}`) và giá trị. Không có biểu thức; những gì một widget chạm tới được chính là danh
sách nguồn.

**Các nguồn:** `time`, `cpu`, `memory`, `disk`, `network`, `gpu`, `battery`, `system`, `media`,
`audio`, `weather`, `settings`.

**Hành động** (nút): `media.previous`, `media.toggle`, `media.next`, `calendar.previous`,
`calendar.next`. Một widget không thể chạy chương trình hay mở địa chỉ.

## An toàn

Widget là dữ liệu, không phải chương trình: không DLL, không script trong giai đoạn này. Hình ảnh
chỉ được đọc từ thư mục của chính widget, với giới hạn kích thước. Truy cập mạng duy nhất là nguồn
thời tiết, cho thành phố người dùng gõ vào (Open-Meteo, có ghi nguồn).

## Hành vi trên màn hình nền

- Mỗi widget một cửa sổ layered, ở cuối thứ tự cửa sổ và thuộc về màn hình nền, nên nó vẫn còn qua
  "show desktop".
- Kéo để di chuyển; nó bám vào cạnh màn hình và các widget khác. Khoá ngăn việc kéo.
- Nhấn chuột phải: cài đặt, khoá, giữ phía trên các cửa sổ, xoá.
- Vị trí được giữ riêng cho từng màn hình theo đơn vị thiết kế tính từ vùng làm việc của màn hình,
  nên chúng sống sót qua thay đổi tỷ lệ và độ phân giải.
- Ẩn khi một chương trình toàn màn hình đang chạy.

## Các giai đoạn

1. Engine, host, widget tích hợp sẵn, thẻ Widget kèm cài đặt. (nhánh này)
2. Chế độ chỉnh sửa với tay nắm đổi kích thước, chia sẻ `.framewidget`, tài liệu cho người dùng.
3. Trình chỉnh sửa trực quan, thư viện cộng đồng.
4. Phần tử hạt và shader, script, nhập từ Rainmeter nếu muốn.

## Kính

Các cửa sổ layered được vẽ bằng phần mềm, nên hiệu ứng làm mờ của chính compositor nằm ngoài tầm
với. Thay vào đó `win/scenery.rs` chụp một bức ảnh cửa sổ hình nền (`PrintWindow`, thu nhỏ còn 256
pixel) trên một luồng riêng của nó, mỗi 2 giây khi nó thay đổi và giãn tới mỗi 12 giây khi không, và
`backdrop.rs` làm mờ nó khi một widget được vẽ. Một bức ảnh mới được chuyển tới theo từng bước, để
kính trên một hình nền đang chuyển động không bị nhảy. Khi không có hình nền của chúng ta, file của
chính Windows được đọc một lần. Bản xem trước của ứng dụng chụp ảnh theo cùng cách.

## Vẽ một bộ sưu tập

26 widget đầu tiên dùng chung một công thức (thẻ tối bo tròn, một màu nhấn, chữ hoa giãn cách) và
đã bị vứt bỏ: chúng trông như được tạo tự động. Một bộ sưu tập bắt đầu từ một vật thật (một chiếc
đồng hồ tráng men, một hoá đơn máy tính tiền, một bảng khởi hành) hoặc một truyền thống chữ, và giữ
đúng vật liệu, tỷ lệ và kiểu chữ của nó. Hai bộ sưu tập không được bị nhầm với nhau, cũng như hai
widget trong một bộ không được là một bố cục với dữ liệu khác. Widget được vẽ ngay trên hình nền đặt
`on_wallpaper` và lấy các màu đã chọn cho mọi widget như vậy.
