<p align="center"><img src="assets/icon.png" width="128" alt="Icon FPSense"></p>

# FPSense

[English](README.md)

Phần mềm đếm giờ và ghi lỗi khi test game (Windows, Rust): overlay đè lên game, tự ghi crash, lỗi driver và nguyên nhân máy sập (BSoD, mất điện, treo cứng).

Tải `fpsense.exe` từ [bản phát hành mới nhất](https://github.com/myjan22/fpsense/releases/latest), để vào một thư mục riêng rồi chạy. Chỉ một file, không cần cài đặt hay quyền admin.

## Các tab

| Tab | Chức năng |
|---|---|
| Tổng quan | Bật overlay, chọn game, chạy/dừng/reset đồng hồ, kết thúc phiên, số liệu hiện tại, nhật ký phiên |
| Hiệu năng | Bật đo FPS, biểu đồ FPS/GPU/nhiệt độ/CPU/RAM của từng phiên, mở file CSV |
| Overlay | Xem trước, theme, bố cục, kích thước, độ đậm nền, ô nào được hiện, khóa click |
| Phím tắt | Đổi hoặc tắt từng phím, báo phím bị app khác chiếm |
| Theo dõi lỗi | Chọn loại lỗi cần ghi, lấy minidump |
| Lịch sử | Đọc log từng phiên, lọc phiên có lỗi, copy, xóa vào Thùng rác |
| Cài đặt | Khởi động cùng Windows, chạy ở khay, nền kính mờ, thông báo, âm thanh |
| Giới thiệu | Phiên bản, link mã nguồn, thông tin máy để dán vào báo lỗi |

Overlay mặc định tắt. Bật lần đầu thì đồng hồ bắt đầu đếm. Lỗi được ghi từ lúc mở app, kể cả khi overlay tắt.
Đóng cửa sổ thì app vẫn chạy ở khay hệ thống. Muốn tắt hẳn: tab Cài đặt > **Thoát hẳn**, hoặc chuột phải icon ở khay.

Kéo phần trống phía trên để di chuyển cửa sổ, nháy đúp để phóng to. Nền kính mờ cần Windows 11 22H2 trở lên, bản cũ hơn dùng nền đặc.

## Chọn game

Tab Tổng quan > **Chọn game**, rồi chọn process (ví dụ `gtav.exe`), hoặc bấm phím tắt khi đang ở trong game.

- Đồng hồ hiện thời gian process đã chạy, tính từ lúc game mở chứ không phải lúc chọn.
- Game đóng thì đồng hồ dừng và log ghi exit code. Mở lại game thì app tự nhận và mở phiên mới.
- **Kết thúc phiên khi game đóng** (mặc định bật): 10 giây sau khi game đóng, file log được đóng và đồng hồ về 0. Khoảng chờ này để log kịp nhận chi tiết crash mà Windows báo trễ.
- FPS, CPU và RAM riêng của game được đo theo process này. Không chọn thì dùng cửa sổ đang mở.

## Kết thúc phiên

Bấm **Kết thúc phiên** ở tab Tổng quan, menu khay hệ thống, thanh nút trên overlay, hoặc `Ctrl+Alt+E`. File log được đóng, đồng hồ về 0 và chờ phiên sau. Khác với Reset, đồng hồ không tự chạy lại ngay.

Trong lúc chờ app vẫn ghi lỗi và màn hình xanh. Nếu không có gì xảy ra thì không để lại file log nào.

## Fullscreen

Borderless, Windowed và phần lớn game fullscreen trên Windows 10/11 đều hiện được overlay. Fullscreen độc quyền thật sự thì không. Khi thấy overlay bị che, app ghi một dòng WARN vào log, báo ở khay hệ thống sau khi bạn thoát fullscreen, và hiện thông báo ở tab Tổng quan. Mỗi lần chạy game chỉ báo một lần.

Windows chỉ cho biết game Direct3D nào đang fullscreen độc quyền, nên game Vulkan/OpenGL có thể không được báo.

Để hiện chữ cả trong fullscreen độc quyền:

1. Cài và mở RivaTuner Statistics Server (RTSS, có trong bộ MSI Afterburner).
2. Tab Overlay > bật **Hiện qua RTSS**.

App chỉ gửi chữ, RTSS mới là phần vẽ, nên vị trí, màu và cỡ chữ chỉnh trong RTSS. RTSS chèn code vào game để vẽ, một số anti-cheat có thể chặn. Hai kiểu overlay độc lập, tắt "Hiện overlay" nếu không muốn thấy cả hai.

## Hiệu năng

Đo mỗi giây, lưu vào file `.csv` cạnh file log. Nếu máy sập, báo cáo có luôn thông số ở giây cuối.

- CPU, RAM: toàn máy (trên overlay) và riêng game (trong CSV).
- GPU usage, nhiệt độ, VRAM: chỉ card NVIDIA.
- FPS: mặc định tắt. Windows chỉ cho đọc sự kiện khung hình khi có quyền admin, nên mỗi lần mở app sẽ hỏi quyền một lần. Chỉ phần đo FPS chạy với quyền admin.
- Biểu đồ trên overlay: dải nằm ngang dưới các ô, 60 giây gần nhất. Chọn FPS, CPU, RAM, GPU, nhiệt độ ở tab Overlay. Số ở góc là giá trị xấu nhất trong 60 giây đó (FPS thấp nhất, các mục khác cao nhất). Bố cục Gọn không có biểu đồ.
- 1% low: tốc độ của 1% khung hình chậm nhất trong phiên.
- Không đo nhiệt độ CPU: việc đó cần cài driver riêng vào Windows.

## Phím tắt mặc định

| Phím | Việc |
|---|---|
| `Ctrl+Alt+S` | Bắt đầu / tạm dừng |
| `Ctrl+Alt+R` | Reset, mở phiên (file log) mới |
| `Ctrl+Alt+E` | Kết thúc phiên |
| `Ctrl+Alt+M` | Đánh dấu bug |
| `Ctrl+Alt+G` | Chọn game đang mở |
| `Ctrl+Alt+L` | Khóa overlay, click xuyên qua |
| `Ctrl+Alt+H` | Bật / tắt overlay |

Phím nào bị app khác chiếm thì tự thêm `Shift`. Tab Phím tắt luôn hiện phím đang dùng thật.

Khi overlay không khóa: kéo chuột trái để di chuyển, rê chuột để hiện thanh nút.

## Log

Nằm trong thư mục `logs` cạnh file exe, mỗi phiên một file. Nếu chỗ đó không ghi được thì dùng `%LOCALAPPDATA%\FPSense\logs`.

Trong lúc chạy, app ghi từ Event Log của Windows:

- App/game crash, treo, lỗi .NET
- GPU driver reset hoặc treo (TDR, LiveKernelEvent), lỗi NVIDIA/AMD/Intel
- Lỗi phần cứng (WHEA), lỗi ổ đĩa, hết RAM ảo

Một số game tự xử lý crash nên Windows không ghi gì: dùng phím theo dõi game để bắt exit code. Nếu bắt được cả hai thì một lần crash sẽ tính là 2 lỗi.

### Khi máy sập

Lúc BSoD không app nào kịp ghi gì, nên app ghi "nhịp tim" xuống ổ đĩa mỗi giây. **Mở lại app sau khi máy khởi động**, nó sẽ thấy phiên bị bỏ dở, đọc Event Log và viết kết luận vào cuối log của phiên đó:

| Tên file | Nghĩa |
|---|---|
| `..._BSOD.log` | Màn hình xanh: mã lỗi, tham số, gợi ý, đường dẫn dump |
| `..._POWERLOSS.log` | Tắt đột ngột mà Windows không ghi được mã BSoD: mất điện, treo cứng, giữ nút nguồn |
| `..._APPKILLED.log` | Chỉ timer bị tắt, máy vẫn bình thường |

Windows có thể mất vài phút sau khi boot mới ghi xong thông tin BSoD, app sẽ tự chờ (tối đa khoảng 5 phút).
Minidump thường cần quyền admin để đọc: tab Theo dõi lỗi > **Lấy minidump (admin)** để copy vào `logs`.

## Cập nhật

Khi mở cửa sổ (và mỗi ngày một lần nếu để mở), app hỏi GitHub có bản mới không. Có thì tab Tổng quan và Giới thiệu sẽ báo. App chỉ tải khi bạn bấm, kiểm tra kích thước và SHA-256, rồi cập nhật khi bạn bấm **Khởi động lại**. Đang có phiên chạy thì phải kết thúc phiên trước. Log và cài đặt được giữ nguyên.

Tắt phần tự kiểm tra ở tab Giới thiệu > **Tự kiểm tra bản mới**. Ngoài việc này app không kết nối mạng, log và số liệu không được gửi đi đâu.

## Giới hạn

- Game chạy **fullscreen độc quyền** (exclusive) có thể che overlay, xem mục Fullscreen. Timer và log vẫn chạy bình thường.
- App không can thiệp vào game (không inject, không hook). RTSS thì có, nếu bạn dùng nó.

## Cấu trúc

App chạy bằng nhiều tiến trình từ cùng một file exe. Phần lõi (đồng hồ, ghi lỗi, overlay) không dùng GPU. Cửa sổ quản lý (`--ui`), phần đo CPU/RAM/GPU (`--sensors`) và phần đo FPS (`--fps`, quyền admin) tách riêng, nên nếu driver GPU làm sập chúng thì phần ghi lỗi vẫn chạy.

## Build

```powershell
cargo test
```

```powershell
cargo build --release
```

File ra ở `target\release\fpsense.exe`.

## Giấy phép

[MIT](LICENSE)
