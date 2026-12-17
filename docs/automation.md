# Tự động hoá & phê duyệt (G17)

Tài liệu vận hành cho rule theo sự kiện và luồng phê duyệt. Nguyên tắc:
**điều kiện là đúng bộ lọc của dạng xem G4** — ai dựng được dạng xem lọc được
thì viết được rule; không học cú pháp mới.

## Rule theo sự kiện

Tạo ở `/app/automation`. Một rule gồm:

- **Sự kiện kích hoạt**: bản ghi tạo / sửa / vào thùng rác / khôi phục, tệp
  upload, mention trong chat.
- **Điều kiện**: bộ lọc G4 trên bảng — cùng hình thức với lọc dạng xem.
- **Hành động** (nhiều hành động xếp theo thứ tự):
  - `notify` — gửi thông báo trong hệ thống cho người chọn;
  - `email` — gửi email qua SMTP cấu hình sẵn;
  - `webhook` — gọi URL ngoài với HMAC như webhook G8;
  - `update_field` — cập nhật trường của bản ghi trúng rule;
  - `create_record` — tạo bản ghi mới ở bảng chỉ định.

Rule chạy trên **worker hiện có** của G8 với giới hạn tần suất và retry như
webhook — không chạy trong request của trình duyệt, UI không bao giờ nằm trên
đường chạy rule.

### Chống chạy loạn

- **Giới hạn độ sâu chuỗi**: rule đụng rule (hành động `update_field` /
  `create_record` lại kích hoạt rule khác) bị giới hạn độ sâu — hai rule móc
  nhau không chạy vô hạn.
- **Tự tắt khi lỗi**: rule lỗi liên tục sau đủ số lần retry chuyển sang tắt
  (`is_active = false`) — bật lại trên giao diện sau khi sửa nguyên nhân.
- **Nhật ký từng lần chạy** kèm audit: mọi lần chạy ghi một dòng nhật ký;
  tắt từng rule ngay trên giao diện.

## Luồng phê duyệt

Gắn với thao tác nhạy cảm: **xoá nhiều bản ghi, đổi cấu trúc bảng, thu hồi
khoá thiết bị E2EE**. Khi bật, thao tác chuyển sang trạng thái chờ và vào
trang **Việc chờ tôi** (`/app/approvals`):

- Duyệt / từ chối kèm lý do; kết quả báo qua hệ thống thông báo hiện có.
- **Ủy quyền khi vắng mặt**: người duyệt chỉ định người dự phòng; hết hạn
  tự chuyển cho người dự phòng.
- Mọi lượt duyệt, ủy quyền đều ghi audit log — ai duyệt, duyệt gì, lúc nào.

## Câu hỏi thường gặp

**Rule có chạy trên nội dung E2EE không?** Rule theo sự kiện vẫn kích hoạt
(vì sự kiện — tạo / sửa — là metadata server thấy được), nhưng hành động
`update_field` trên ô đã mã hoá chỉ thấy chuỗi mù: server không có bản rõ.
Không có tính năng 2.0 nào bắt tắt E2EE mới dùng được — rule nói riêng làm
được những gì server thấy, những gì cần khoá thì chạy ở client.

**Rule chạy lan bao xa?** Trong cùng một máy chủ, theo sự kiện và độ sâu
cho phép; federation không kích hoạt rule bên nhận (mirror chỉ đọc).

## Kiểm tra

`scripts/smoke_2_0.sh` chạy đủ smoke G17: rule mẫu (tạo bản ghi → thông báo
+ webhook) tự chạy, rule lỗi liên tục tự tắt, phê duyệt đúng người có quyền,
ủy quyền hết hạn chuyển đúng người dự phòng, hai rule móc nhau dừng đúng chỗ.
