# Dashboard & báo cáo (G16)

Tài liệu vận hành cho dashboard gắn với từng base và báo cáo định kỳ. Nguyên
tắc: **widget không học cú pháp mới** — bộ lọc là đúng bộ lọc của dạng xem
(G4); bảng lớn thì tổng hợp tính sẵn trên worker, mở trang chỉ đọc kết quả.

## Dựng dashboard đầu tiên

1. Vào base → tab **Dashboard** → "Dashboard mới". Mỗi người một bố cục
   riêng; chia sẻ link chỉ đọc dùng cơ chế của G4.
2. Thêm widget — 6 loại:

| Loại | Làm gì | Cần khai báo |
| --- | --- | --- |
| `stat` (số) | count / sum / avg / min / max một trường | bảng, hàm, trường |
| `bar` (cột) / `hbar` (thanh ngang) | nhóm theo một trường | bảng, trường nhóm |
| `pie` (tỉ lệ) | tỉ lệ theo trường nhóm | bảng, trường nhóm |
| `line` (chuỗi thời gian) | theo ngày / tháng / năm | bảng, trường ngày, độ mịn |
| `table` (top-N) | bảng N dòng đầu theo tổng | bảng, trường nhóm, N |

3. Bộ lọc widget: chọn **dạng xem** làm nguồn lọc, hoặc đè thêm điều kiện
   riêng — cùng bộ lọc G4, không học cú pháp mới.
4. Sắp xếp bằng kéo thả (HTMX); cấu hình lưu theo người dùng như metadata
   dạng xem.

Đồ thị SVG render **phía server** — không có thư viện chart ngoài, không nạp
JS thêm, CSP giữ nguyên. Widget cập nhật realtime qua đúng hub SSE của G7:
một trình duyệt sửa bản ghi, widget trình duyệt kia đổi trong ~1 giây.

## Bảng lớn: tổng hợp tính sẵn

Từ ngưỡng bảng lớn, widget **không quét trực tiếp** khi mở trang: worker
tổng hợp trước theo lịch (hoặc khi số bản ghi đổi vượt ngưỡng) vào bảng
`dash_aggregates`, trang chỉ đọc kết quả sẵn kèm mốc `computed_at`. Dashboard
trên bảng 100 nghìn dòng mở dưới 2 giây là nhờ tầng này.

## Báo cáo định kỳ qua email

Worker gửi báo cáo dashboard định kỳ qua SMTP (biến cấu hình):

| Biến | Mặc định | Ý nghĩa |
| --- | --- | --- |
| `ZB_SMTP_HOST` | trống | relay SMTP; trống = tắt báo cáo email |
| `ZB_SMTP_PORT` | 25 | cổng relay (plaintext) |
| `ZB_SMTP_FROM` | zentbase@localhost | địa chỉ người gửi |

Đặt lịch gửi trong trang chi tiết dashboard. Xuất PNG / PDF kèm số liệu
tại thời điểm xuất cũng từ trang đó.

## E2EE

Widget trên base đã bật E2EE **không tổng hợp ở server** — số liệu tính ở
client sau khi mở khoá; server chỉ thấy ciphertext (nguyên tắc 10). Widget
cũng không lộ số liệu của bản ghi người xem không có quyền: tổng hợp chạy
qua đúng tầng quyền hiện có, kiểm tra bằng tài khoản bị giới hạn trong
smoke test 2.0-G16.

## Kiểm tra

`scripts/smoke_2_0.sh` chạy đủ smoke G16: dashboard bảng lớn qua tổng hợp
tính sẵn, quyền widget, realtime, xuất PNG/PDF, báo cáo định kỳ.
