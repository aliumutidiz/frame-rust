# Cảnh Wallpaper Engine trong Âm nhạc

Bạn có thể giữ một cảnh Wallpaper Engine yêu thích trên màn hình trong khi Âm nhạc hiển thị bài hát đang phát. Ví dụ, cứ để màn hình chính như cũ và đặt trình phát lên trên một cảnh không có tiếng ở màn hình thứ hai.

## Chọn một cảnh

1. Đảm bảo cảnh xuất hiện trong thư viện của bạn.
2. Mở **Âm nhạc**. Trong **Màn hình**, chọn nơi bạn muốn đặt trình phát. Để các màn hình desktop khác không thay đổi, hãy dùng chế độ độc lập trên từng màn hình và chỉ chọn màn hình bạn muốn.
3. Trong **Giao diện → Nền**, mở danh sách bên dưới **Chọn một hình ảnh…**. Chọn một dự án trong **Cảnh Wallpaper Engine**.
4. Nhấn **Áp dụng lên màn hình nền**. Nếu Âm nhạc đã đang chạy, thay đổi nền sẽ tải lại nó. Bản xem trước minh họa bố cục trình phát; cảnh thật chạy trên màn hình nền.

Chọn **Nền tích hợp sẵn** để quay lại nền Âm nhạc được tạo sẵn, hoặc chọn một hình ảnh để dùng ảnh tĩnh. Nhấn một kiểu tích hợp sẵn hoặc chọn một hình ảnh sẽ xóa lựa chọn cảnh. Làm mờ, độ sáng và độ mờ đục áp dụng cho hình ảnh.

## Điều cần biết

- Âm nhạc vẽ ảnh bìa, thông tin bài hát, thanh tiến trình, trình trực quan hóa và các nút điều khiển được hỗ trợ lên trên cảnh. Các công tắc bật/tắt hiện có của nó vẫn áp dụng.
- Âm thanh của cảnh vẫn tắt. Khi bật **Hình nền phản ứng với âm thanh**, một cảnh phản ứng với âm thanh có thể chạy theo âm thanh hệ thống ngay cả khi trình trực quan hóa của Âm nhạc đang tắt. Tắt cài đặt đó sẽ ngăn cảnh nhận phổ âm thanh, trong khi trình trực quan hóa của Âm nhạc vẫn dùng được.
- Âm nhạc dùng một cài đặt cảnh chung cho các màn hình nơi nó chạy. Lựa chọn màn hình quyết định nơi Âm nhạc xuất hiện.
- Cảnh động cần nhiều xử lý cho mỗi khung hình hơn một hình ảnh tĩnh. Cảnh đã chọn giữ nguyên bộ kết xuất và cách xử lý màn hình hiện có của nó.
- Nếu một cảnh bị thiếu hoặc không tải được, Âm nhạc có thể khởi động với nền tích hợp sẵn. Khôi phục cảnh rồi tải lại Âm nhạc, hoặc chọn một nền khác. Các dự án video, web, ứng dụng, Live2D và preset nằm ngoài bộ chọn này.

## Cài đặt và worker

`music.background_wallpaper_path` lưu thư mục dự án cảnh chứa `project.json`. Các cài đặt cũ không có khóa này giữ nguyên nền hiện tại của chúng. Một lựa chọn cảnh không rỗng được ưu tiên hơn `music.background_path`, cài đặt hình ảnh tĩnh. Ứng dụng đọc dự án ngay tại vị trí của nó.

Để thử một cảnh với một [bản build cục bộ](../BUILDING.vi.md) trên Windows, hãy thay thư mục của nó vào bên dưới. Cửa sổ giả lập đóng sau 20 giây và không động đến các gán màn hình nền.

```powershell
.\target\release\frame-tools.exe run-music --synthetic --fps 30 --seconds 20 --music-background-wallpaper "D:\Wallpapers\Waves"
```

Lựa chọn trên dòng lệnh ghi đè cảnh đã lưu cho lần chạy đó. Hãy dùng giao diện và worker từ cùng một bản build.
