# E2EE — Mã hoá đầu-cuối cho không gian riêng tư (G13)

## Bật E2EE (từng người dùng, từng không gian)

E2EE **tắt mặc định** — người dùng tự bật cho không gian riêng của mình:

1. Vào **Khoá & mã hoá** (`/app/keys`) — trình duyệt sinh cặp khoá
   RSA-OAEP-4096 bằng WebCrypto; khoá riêng non-extractable, nằm trong
   IndexedDB **của thiết bị này**, không bao giờ rời thiết bị. Ghi lại
   fingerprint 16 ký tự hex hiển thị để đối chiếu sau.
2. **Bắt buộc tải bản sao lưu khoá** và bấm xác nhận đã lưu — bước này không
   bỏ qua được. Cất tệp này cẩn thận: mất hết thiết bị và mất tệp này = mất
   nội dung (xem dưới). Không có cửa sau.
3. Ở thư mục tệp hoặc base muốn riêng tư, chọn **"Bật mã hoá"** — hệ thống
   sinh DEK (AES-GCM-256) cho không gian đó, bọc bằng khoá công khai của
   thiết bị rồi mã hoá nội dung đi qua.
4. Thiết bị khác: đăng nhập rồi vào `/app/keys` — thiết bị mới ở trạng thái
   "chờ xác nhận"; từ một thiết bị đã có, xác nhận để bọc DEK cho thiết bị
   mới. Sau đó thiết bị mới đọc được nội dung như thường.

Cảnh báo khi bật: người dùng thấy rõ mất khoá là mất dữ liệu, và server
vẫn thấy kích thước / thời gian / số lượng (xem dưới). Không gian E2EE
không federate (G18), không vào backup máy chủ, plugin không chạm được
(G19) — mỗi tính năng 2.0 vẫn dùng được: chat phòng riêng, soạn thảo
Markdown, dashboard tính ở client.

## Mô hình tin cậy

Với nội dung trong không gian riêng tư, **máy chủ vận hành không thể đọc — kể cả khi có toàn quyền truy cập DB và storage.**

- Cặp khoá người dùng sinh ở client (WebCrypto, RSA-OAEP-4096); khoá riêng non-extractable, giữ trong IndexedDB của trình duyệt, **không bao giờ rời thiết bị**. Server chỉ giữ bản công khai (`e2ee_devices.public_jwk`) kèm fingerprint 16 ký tự hex hiển thị để đối chiếu.
- Mỗi không gian riêng tư (thư mục tệp riêng, base riêng) có một DEK (AES-GCM-256) sinh ngẫu nhiên; DEK được bọc bằng khoá công khai **của từng thiết bị** (`e2ee_wrapped_deks`) — không đặt trên mật khẩu đăng nhập.
- Nội dung tệp **và tên tệp** đều được mã hoá: DB chỉ thấy placeholder `e2ee-<hash>` và `e2ee_name_enc` (ciphertext), storage chỉ thấy ciphertext.

## Server vẫn thấy gì

Kích thước tệp, thời gian tạo/sửa, số lượng tệp, cấu trúc thư mục tồn tại (không thấy tên). Metadata bảng của base E2EE (tên bảng, tên trường) vẫn cleartext vì server cần dựng bảng vật lý; dữ liệu từng bản ghi là ciphertext.

## Đổi mật khẩu

Đổi mật khẩu **không ảnh hưởng** nội dung riêng tư: khoá thiết bị và DEK không liên quan mật khẩu Argon2 — đổi mật khẩu chỉ đăng xuất phiên khác, khoá E2EE nằm trong IndexedDB và ciphertext của thiết bị không đổi.

## Thu hồi thiết bị

- Thêm thiết bị mới phải được xác nhận từ thiết bị đã có: thiết bị mới ở trạng thái "chờ xác nhận" cho tới khi một thiết bị đã xác nhận bọc DEK cho nó.
- Thu hồi xoá thiết bị và mọi bản DEK bọc cho nó, đồng thời **quay khoá** (generation++) các không gian liên quan; các thiết bị còn sống bọc lại DEK mới. Thiết bị bị thu hồi không còn đường đọc nội dung sau thời điểm thu hồi.

## Sao lưu khoá

Bật E2EE lần đầu **bắt buộc** tải bản sao lưu khoá (khóa công khai + DEK bọc) và xác nhận đã lưu (`e2ee_user_state.backup_ack_at`). Bản sao lưu do client ghép; server chỉ cột tạm để tải lại khi chưa kịp lưu.

## Mất khoá = mất dữ liệu

Không có cửa sau — kể cả quản trị viên hệ thống cũng không giải được. Backup máy chủ (dump DB + storage) **không chứa khoá riêng** và không thể khôi phục nội dung riêng tư nếu mất hết thiết bị và bản sao lưu.

## API

Toàn bộ thao tác nằm ở `/api/v1/e2ee` (xem `/api/openapi.json`, tag `e2ee`): trạng thái, thiết bị (đăng ký / xác nhận / thu hồi), không gian, wrapped-deks, backup, upload/tải tệp ciphertext.

## Kiểm tra

`scripts/smoke_g13.sh` (hoặc `./scripts/smoke_2_0.sh` chạy cả bảy giai đoạn)
dựng server thật rồi dump toàn bộ DB + storage soi bằng công cụ ngoài: không
suy ra được nội dung riêng tư; đổi mật khẩu không ảnh hưởng nội dung; thu hồi
thiết bị cũ không mở được nội dung sau thời điểm thu hồi.
