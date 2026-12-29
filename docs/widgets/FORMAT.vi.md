# Viết một widget

Một widget là một thư mục chứa `widget.json` và, nếu muốn, hình ảnh cùng phông chữ. Widget của bạn nằm trong
`%APPDATA%\frame-rust\widgets\<id>\`; lưu file sẽ cập nhật màn hình nền trong vòng một giây.

```json
{
  "name": "Simple clock",
  "description": "Hours and minutes",
  "category": "clock",
  "set": "Mine",
  "author": "you",
  "size": [200, 90],
  "settings": [
    { "key": "text", "type": "color", "label": "Letters", "default": "#ffffff" }
  ],
  "palettes": [ { "name": "Ink", "values": { "text": "#16181d" } } ],
  "elements": [
    { "type": "text", "w": 200, "h": 90, "text": "{time:HH:mm}", "size": 64, "font": "Jost",
      "color": "{settings.text}", "fit": true }
  ]
}
```

- `category`: `clock`, `calendar`, `system`, `media`, `weather` hoặc `misc`. `set` nhóm các widget được vẽ
  giống nhau.
- `"on_wallpaper": true` cho một widget không có nền riêng: nó lấy các màu `text` và `accent`
  mà người dùng chọn cho mọi widget như vậy.
- Kích thước là đơn vị ở tỷ lệ 100%. Các phần tử được vẽ theo thứ tự, phần tử sau nằm trên.
- `palettes` là các lựa chọn cài đặt làm sẵn; người dùng chọn một bằng một cú nhấn.
- `fonts`: `["MyFont.ttf"]`, các file trong thư mục mà các đoạn chữ có thể gọi tên họ phông của chúng.
- Không chương trình, script, địa chỉ web hay file nào ngoài thư mục.

## Mọi phần tử

| Trường | Ý nghĩa |
|---|---|
| `type` | phần tử nào, xem bên dưới |
| `x`, `y`, `w`, `h` | hộp của nó |
| `visible` | chỉ được vẽ khi điều này đúng: `"{media.playing}"`, `"!{media.present}"`, `"{cpu.usage} > 80"`, `"{settings.style} = tall & {time.hour} >= 18"`. Các dấu `= != > < >= <=`, nối bằng `&` (trước) và `\|` |
| `opacity` | 0 đến 1 |
| `rotate` | độ theo chiều kim đồng hồ: một số, `"{time.minuteAngle}"`, hoặc một tổng như `"{audio.left} * 0.9 - 45"` |
| `pivot` | `[x, y]` để quay quanh, theo đơn vị widget (tâm hộp khi không có) |
| `shift` | `["{disk.usage} * 1.2", "0"]`: dịch phần tử sang phải và xuống |
| `repeat` | `{ "count": 7, "dx": 40, "dy": 0, "turn": 0, "from": 0 }`: các bản sao, mỗi bản dịch và quay thêm một bước; `{i}` trong mọi đoạn chữ là số của bản sao |

Màu sắc là `"#RRGGBB"`, `"#RRGGBBAA"`, một ràng buộc (`"{settings.text}"`), một ràng buộc kèm hậu tố alpha
(`"{settings.text}80"`), một gradient `{ "from": "#…", "to": "#…", "angle": 90, "radial": false }`
(0 chạy trái sang phải, 90 trên xuống dưới) hoặc `{ "stops": [[0, "#…"], [0.4, "#…"], [1, "#…"]], "angle": 90 }`.
Một gradient xuyên tâm nhận `"center": ["0.3", "0.2"]` (phần của hộp; số, ràng buộc hoặc tổng) và
`"reach": 1.4` (1 kết thúc ở các cạnh hộp). Hai kiểu sơn nữa:

- `{ "glass": 26, "tint": "#ffffff2b", "saturation": 1.3, "letters": "{settings.text}" }`: hình nền
  phía sau widget, làm mờ bấy nhiêu đơn vị, với một màu phủ lên trên. `letters`
  gọi tên màu của thứ được viết trên đó, và giữ kính đủ tối hoặc đủ sáng cho màu ấy. Mọi
  hình dạng đều có thể là kính, và chữ cũng vậy.
- `{ "grain": 0.09 }`: các hạt mịn, 0 đến 1, phủ lên các màu trơn.

## Các phần tử

| `type` | Các trường (mặc định) |
|---|---|
| `rect` | `fill`, `stroke`, `stroke_width` (1), `radius` (0), `dash`, `shadow` (một bóng mềm, một màu), `shadow_size` (12) |
| `circle` | `fill`, `stroke`, `stroke_width` (1), `dash`: hình tròn bên trong hộp |
| `line` | `color`, `width` (1), `round`, `dash`: từ (x, y) đến (x+w, y+h) |
| `path` | `d` (dữ liệu path SVG từ góc hộp), `view` `[w, h]` mà dữ liệu được vẽ cho (rồi co giãn theo hộp), `fill`, `stroke`, `stroke_width`, `shadow` (một màu), `shadow_size` (12), `shadow_drop` (0). Một hình thứ hai bên trong hình đầu là một lỗ |
| `symbol` | `name`, `color`, `width` (1.6, của một hình vẽ rộng 24), `filled`. Tên: `{weather.icon}`, `sun moon partly cloudy fog rain snow storm drop wind sunrise sunset heart bolt note cpu memory disk down up battery clock play pause next previous thermometer location` |
| `ticks` | các vạch quanh một mặt số: `count`, `length`, `width` (1), `color`, `start` (0 là mười hai giờ), `sweep` (360), `skip` (bỏ qua mỗi vạch thứ n), `value` + `max` (100) + `track` để chỉ sáng một số vạch, như một đồng hồ đo |
| `text` | `text`, `size` (16), `weight` (thin light regular medium semibold bold black), `font`, `color`, `align` left/center/right, `valign` top/middle/bottom (middle), `spacing`, `uppercase`, `italic`, `fit` (co lại theo chiều rộng hộp), `wrap`, `line_height` (phần của size), `outline` (chỉ vẽ các cạnh, rộng bấy nhiêu), `shadow` (một bóng cứng, một màu), `glow` (ánh sáng quanh các chữ cái, một màu), `glow_size` (12), `plain` (không dấu, cho phông thiếu dấu). Chữ dài kết thúc bằng dấu ba chấm trừ khi có `fit` hoặc `wrap` |
| `matrix` | chữ chấm 5x7: `text`, `color`, `off`, `align`; hoặc một hình `@sun … @heart`, `@{weather.icon}` |
| `image` | `source` (một file, hoặc `{media.cover}`), `radius` (một nửa hộp làm nó tròn), `fit` cover/contain, `duotone` `["#dark", "#light"]` |
| `ring` | `value`, `max` (100), `thickness` (6), `color`, `track`, `start`, `sweep` (360), `dash`, `flat` (đầu cắt thẳng) |
| `bar` | `value`, `max` (100), `color`, `track`, `radius`, `vertical` |
| `graph` | `source` (`cpu.usage`, không dấu ngoặc nhọn), `max` (mức cao nhất đã thấy khi không có), `floor` (mức thấp nhất có thể), `color`, `fill`, `width` (2), `style` line/bars, `points` (90) |
| `spectrum` | `style` bars/blocks/wave/radial, `bars` (32), `gap` (3), `color`, `radius`, `mirror`, `segment` (chiều cao đèn, hoặc độ rộng đường của một sóng), `off` (đèn chưa sáng, hoặc phần tô dưới một sóng), `inner` (bán kính nơi các tia bắt đầu) |
| `calendar` | `color`, `muted` (tên thứ, cuối tuần), `accent` (dấu của hôm nay), `accent_text`, `size` (13), `font`, `weight`, `mark` circle/square/ring/underline, `heads` (true), `others` (màu ngày của các tháng kề), `sunday_first` (`"{settings.sunday}"`) |
| `button` | `action` `media.previous media.toggle media.next calendar.previous calendar.next calendar.today`, `icon` `play pause toggle next previous left right none`, `color`. `none` làm một hình vẽ bên dưới nó nhấn được |

## Phông chữ

Các phông đã cài, và những phông này, đi kèm ứng dụng: Barlow Condensed (medium, bold), Big Shoulders
Display (thin đến black), Bodoni Moda (regular đến black), Caveat (chữ viết tay), Courier Prime, DM Mono
(regular, medium), DSEG7 Classic (chữ số của một LCD), DSEG14 Classic (chữ cái của một LCD, chỉ chữ hoa: dùng
`uppercase` và `plain`), Gruppo, Jost (thin đến black), Libre Barcode 39 (`*TEXT*`), Limelight, Megrim,
Michroma, Pixelify Sans (regular đến bold). Một đoạn chữ phông không viết được sẽ được đặt bằng Segoe UI.

## Giá trị

`{source.field:format}`. Định dạng số `0`, `00`, `0.0`, `floor`, `bytes`, `rate`, `duration`
(`3:42:00`, `3d 3h`), `uptime` (`3h 42m`), `bar20` (hai mươi ký tự █ và ░). Định dạng chữ `upper`, `lower`. Một giá trị
thiếu hiển thị là `–`.

| Nguồn | Các trường |
|---|---|
| time | `{time:HH:mm}`; mẫu `HH H hh h mm ss tt dddd ddd dd d MMMM MMM MM M yyyy yy`, `'quoted'`. Số: `time.h1 h2 m1 m2 s1 s2 d1 d2 o1 o2` (mỗi chữ số của giờ, phút, giây, ngày và tháng) `time.hour minute second day month year weekday` (0 là thứ Hai) `hourAngle minuteAngle secondAngle dayProgress weekProgress monthProgress yearProgress moonPhase` (0 trăng mới, 0.5 trăng tròn) `moonLight` (phần trăm) |
| các ngày khác | `{time+1d:dddd}` ngày mai, `{time+-1d:d}` hôm qua, `{week+0:d}` thứ Hai của tuần này đến `{week+6:d}` Chủ nhật |
| giờ của một thành phố | một cài đặt `{ "key": "city1", "type": "city", "label": "City", "default": "Tokyo" }` cho `{city1:HH:mm}`, `{city1.hourAngle}`, `{city1.hour}`; tên của nó là `{settings.city1}` |
| calendar | `calendar.month year current`: tháng mà các nút đã chuyển tới |
| countdown | `countdown.days hours minutes ready passed`, từ một cài đặt `text` `date` (`2027-01-01`; trống nghĩa là Tết Dương lịch tiếp theo) |
| cpu, gpu | `cpu.usage`, `gpu.usage` |
| memory, disk | `usage used free total` (byte; ổ hệ thống) |
| network | `network.down up` (byte mỗi giây) |
| battery | `battery.present level charging` |
| system | `system.uptime` (giây), `user`, `computer` |
| media | `media.present playing title artist album position duration progress`, `{media.cover}` |
| audio | `audio.left right level`: độ lớn, 0 đến 100, rơi như một kim |
| weather | `weather.ready city temperature feels high low humidity wind uv condition icon sunrise sunset sun` (0 lúc mặt trời mọc, 100 lúc mặt trời lặn) `daylight`; `weather.celsius highCelsius lowCelsius` bất kể đơn vị hiển thị, cho thang đo và màu sắc; `weather.day0` (hôm nay) đến `weather.day5`: `.icon .high .low .highCelsius .lowCelsius .condition`. Cần một cài đặt `text` `city`; có thể có một cài đặt `choice` `units` (`metric`, `imperial`) |
| word | các từ trong ngôn ngữ của ứng dụng: `processor memory graphics disk free used network download upload battery charging noBattery uptime nothingPlaying playing paused days hours minutes today week month year day until newYear feels humidity wind sunrise sunset moon total waiting clear partly cloudy fog drizzle rain snow storm` |
| settings | `{settings.<key>}` |

Chỉ các nguồn một widget đang hiển thị gọi tên mới được đọc, và nó chỉ được vẽ lại khi thứ nó hiển thị
thay đổi. Giây tốn một lần vẽ mỗi giây; âm thanh tốn ba mươi. Kính tốn vài lần vẽ mỗi lần
hình nền đã di chuyển, được xem xét mỗi 2 đến 12 giây.

## Cài đặt

```json
{ "key": "text", "type": "color", "label": "Letters", "default": "#ffffff" }
{ "key": "size", "type": "number", "label": "Size", "default": 4, "min": 1, "max": 10, "step": 1 }
{ "key": "seconds", "type": "toggle", "label": "Seconds", "default": true }
{ "key": "style", "type": "choice", "label": "Style", "default": "tall", "options": ["tall", "wide"] }
{ "key": "city", "type": "text", "label": "City", "default": "Istanbul" }
{ "key": "city1", "type": "city", "label": "City", "default": "Tokyo" }
{ "key": "font", "type": "font", "label": "Font", "default": "Jost" }
```

Dùng các khóa `text`, `accent` và `back` cho các màu chính.

## Thử nó

```
frame-tools render-widget <id>... --folder <widgets folder> --out preview.png --scale 2
```

`--idle` hiển thị nó khi không có gì đang phát, chưa có thời tiết và không có pin; `--language en`;
`--set accent=#ff0000`; `--on photo.jpg` vẽ nó trên một hình ảnh, nhìn qua kính của nó;
`--at 07-14-18-30` (tháng, ngày, giờ, phút) và `--weather 63,24` (mã WMO, °C) hiển thị các thời điểm khác.
`frame-tools render-widget dial-wall@40,60 plain-song@1500,980,1.4 --desktop --on photo.jpg --out desk.png`
đặt chúng lên một hình ảnh như trên màn hình nền.
