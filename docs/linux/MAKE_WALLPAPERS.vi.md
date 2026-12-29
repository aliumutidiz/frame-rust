# frame-rust trên Linux: tự làm hình nền

Hình nền dễ nhất là một video hoặc hình ảnh duy nhất. Một trang web là bước tiếp theo, và một cảnh là
khó nhất. Để thêm và chọn hình nền, xem [hướng dẫn người dùng](USER_GUIDE.vi.md). Các lệnh
kiểm tra và ghi chú về hành vi bên dưới được viết cho Linux.

## Tệp được hỗ trợ

| Loại | Tệp |
|---|---|
| Video | `.mp4` `.mkv` `.webm` `.mov` `.avi` `.m4v` `.wmv` |
| Hình động | `.gif`, `.webp` động |
| Hình tĩnh | `.png` `.jpg` `.jpeg` `.webp` `.bmp` |
| Trang web | `.html` `.htm` |
| Cảnh | Một thư mục cảnh Wallpaper Engine hoặc tệp `.pkg` |
| Mô hình Live2D | `*.model3.json`, cùng các tệp nó tham chiếu tới |
| Tệp nén | `.zip` `.7z`, được giải nén khi nhập (tối đa 1 GiB và 5000 tệp). `.rar` không hoạt động. |

Chương trình (hình nền `.exe`) không hoạt động trên Linux.

WebP động được phát bởi engine web. Nó dùng nhiều bộ nhớ hơn, và các cài đặt tốc độ và tốc độ khung hình
không áp dụng cho nó.

Một video hoặc hình ảnh không cần gì khác: thêm tệp bằng **Nhập**.

## Bố cục thư mục

Một hình nền với tiêu đề, bản xem trước và cài đặt riêng là một thư mục:

```text
my-web/
  project.json     describes the wallpaper
  index.html       the file named in "file"
  preview.jpg      thumbnail shown in the library (optional)
```

## project.json

| Trường | Ý nghĩa |
|---|---|
| `title` | Tên hiển thị trong thư viện |
| `type` | `video`, `web`, `scene` hoặc `live2d` |
| `file` | Tệp chính, dưới dạng đường dẫn bên trong thư mục. `..` không được phép. |
| `preview` | Tệp hình thu nhỏ. Không có nó, `preview.jpg`, `.png`, `.gif` hoặc `.jpeg` được dùng. |
| `tags` | Danh sách từ |
| `general.properties` | Cài đặt người dùng có thể thay đổi trong khung bên phải |

Mỗi mục trong `general.properties` có một tên và các trường này:

| Trường | Ý nghĩa |
|---|---|
| `type` | `bool`, `slider`, `color`, `combo`, `textinput`, hoặc `text` (một tiêu đề) |
| `text` | Nhãn hiển thị cho người dùng |
| `value` | Giá trị bắt đầu. Một màu là `"r g b"`, mỗi thành phần từ 0 đến 1. |
| `min`, `max` | Phạm vi của một thanh trượt |
| `options` | Các lựa chọn của một combo: một danh sách `{ "label": ..., "value": ... }` |
| `order` | Vị trí trong danh sách |

## Ví dụ hình nền web

Tạo một thư mục tên `my-web` với hai tệp này.

`project.json`:

```json
{
  "title": "Slow Circle",
  "type": "web",
  "file": "index.html",
  "general": {
    "properties": {
      "circlecolor": { "order": 0, "text": "Circle color", "type": "color", "value": "0.3 0.6 1.0" },
      "speed": { "order": 1, "text": "Speed", "type": "slider", "value": 1, "min": 0, "max": 3 }
    }
  }
}
```

`index.html`:

```html
<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; height: 100%; overflow: hidden; background: #101418; }
  canvas { display: block; width: 100%; height: 100%; }
</style>
</head>
<body>
<canvas></canvas>
<script>
  const canvas = document.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  let color = "rgb(77, 153, 255)";
  let speed = 1;
  let angle = 0;
  let last = 0;

  // frame-rust calls this with the values from project.json, and again when you change them.
  window.wallpaperPropertyListener = {
    applyUserProperties(props) {
      if (props.circlecolor) {
        const rgb = props.circlecolor.value.split(" ").map(v => Math.round(v * 255));
        color = "rgb(" + rgb.join(",") + ")";
      }
      if (props.speed) speed = Number(props.speed.value);
    }
  };

  function resize() {
    canvas.width = window.innerWidth;
    canvas.height = window.innerHeight;
  }
  window.addEventListener("resize", resize);
  resize();

  // requestAnimationFrame follows the frame rate limit and stops while the wallpaper is paused.
  function draw(now) {
    angle += Math.min(now - last, 100) / 1000 * speed;
    last = now;
    const w = canvas.width, h = canvas.height;
    const orbit = Math.min(w, h) * 0.25;
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.arc(w / 2 + Math.cos(angle) * orbit, h / 2 + Math.sin(angle) * orbit, orbit * 0.3, 0, Math.PI * 2);
    ctx.fill();
    requestAnimationFrame(draw);
  }
  requestAnimationFrame(draw);
</script>
</body>
</html>
```

Để thêm nó, dùng **Nhập**, rồi **Nhập thư mục…**, và chọn `my-web`.

### Trang web có thể dùng gì

- `window.wallpaperPropertyListener` với `applyUserProperties`, `applyGeneralProperties`
  (cho `fps` và `language`) và `setPaused`.
- `wallpaperRegisterAudioListener` cho trình trực quan hóa âm thanh, và các
  hàm `wallpaperRegisterMedia...Listener` cho nội dung trình phát phương tiện đang phát. Không có
  ảnh bìa album trên Linux.
- Chuyển động chuột tới được trang trên GNOME. Nhấp và kéo không bao giờ tới được.
- Mỗi thư mục hình nền có `localStorage` riêng.
- Các liên kết chuyển hướng tới trang web bị chặn trừ khi bạn bật **Cài đặt**, **Phát lại &
  Quy tắc**, **Cho phép hình nền web mở trang web**.

Hình nền web chạy trong hộp cát. Xem [Xử lý sự cố](TROUBLESHOOTING.vi.md) nếu chúng không khởi động.

## Ví dụ cảnh

Cảnh dùng định dạng của Wallpaper Engine. Không có trình chỉnh sửa Wallpaper Engine bạn chỉ viết được
những cảnh rất đơn giản bằng tay. Một bảng màu trơn:

`project.json`:

```json
{ "title": "Plain Panel", "type": "scene", "file": "scene.json" }
```

`scene.json`:

```json
{
  "general": {
    "orthogonalprojection": { "width": 1920, "height": 1080 },
    "clearcolor": "0.05 0.08 0.2"
  },
  "objects": [
    { "name": "panel", "solid": true, "color": "0.9 0.4 0.1", "origin": "960 540 0", "size": "600 300" }
  ]
}
```

Cảnh phản ứng với nhấp chuột không hoạt động trên Linux. Nhiều cảnh Workshop cần thư mục
tài nguyên Wallpaper Engine, đi kèm bản Wallpaper Engine riêng của bạn.

## Kiểm tra trước khi dùng

Các lệnh này là tùy chọn. Chạy chúng trong Terminal từ thư mục chứa `my-web`.

Kiểm tra thư mục được nhận diện (không mở cửa sổ):

```sh
frame-tools list-library --extra-dir .
```

Vẽ một khung hình của một cảnh vào một tệp hình ảnh (không mở cửa sổ):

```sh
frame-tools render-scene my-scene --out scene.png --size 960x540
```

Hiển thị một hình nền web trên màn hình nền trong 30 giây:

```sh
frame-tools run-web my-web --seconds 30
```

## Giữ cho nhẹ

- Giới hạn mặc định là 30 khung hình mỗi giây (**Tốc độ khung hình mục tiêu** trong Cài đặt). Vẽ bằng
  `requestAnimationFrame` để trang của bạn theo nó.
- Giới hạn không làm chậm video. Chúng phát ở tốc độ khung hình riêng, nên lưu chúng ở
  30 khung hình mỗi giây.
- Trong lúc tạm dừng, `requestAnimationFrame`, `setInterval`, video và hoạt ảnh CSS dừng, và
  `document.hidden` là true. Chuỗi `setTimeout` tiếp tục chạy, nên tránh chúng cho hoạt ảnh.
- Một cửa sổ chỉ che một phần hình nền không tạm dừng nó.
- Dùng một video không lớn hơn màn hình của bạn.

## Giấy phép

Trước khi bạn dùng hoặc chia sẻ thứ gì đó bạn đã tải xuống, kiểm tra giấy phép của nó cho phép gì.

| Nguồn | Điều đó thường có nghĩa là gì |
|---|---|
| Wallhaven, MotionBGs, Wallsflow | Cho việc sử dụng riêng của bạn. Đừng chia sẻ hoặc đăng lại. |
| NASA | Phạm vi công cộng |
| Wikimedia | CC0 và phạm vi công cộng được tự do sử dụng. CC-BY cần bạn nêu tên tác giả. CC-BY-SA còn cần bạn chia sẻ thay đổi dưới cùng giấy phép. |
| Danh mục miễn phí | MIT |
| Steam Workshop | Do từng người sáng tạo đặt |

Hình nền tải xuống bằng **Tải xuống & áp dụng** giữ tác giả, giấy phép và địa chỉ nguồn trong
trường `description` của `project.json` của chúng, khi nguồn đã cho chúng. Đừng đưa tác phẩm của người
khác, hoặc tệp từ Wallpaper Engine, vào thứ gì đó bạn đăng mà không có phép.
