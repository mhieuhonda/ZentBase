# Chat & soạn thảo cộng tác (G14 + G15)

Hai tính năng realtime của 2.0, cùng chạy trên **duy nhất một hub SSE của
G7** — không kênh riêng: presence, chat, con trỏ soạn thảo, số liệu
dashboard, sự kiện rule đều nghe từ đó.

## Chat nội bộ

- **Phòng 1-1, nhóm, kênh gắn base**: tạo ở `/app/chat`; thành viên và
  quyền dùng lại hệ role hiện có — không có bảng quyền mới.
- **Tin nhắn**: text, đính tệp từ kho, @mention; đã xem / chưa đọc; sửa
  trong vòng 5 phút; lịch sử tải theo khối; tìm kiếm dùng FTS của
  PostgreSQL, **lọc quyền trước khi trả kết quả** — gõ tên phòng không
  thấy được tin của phòng mình không có quyền.
- **Realtime**: hai trình duyệt nhắn tin thấy nhau trong ~1 giây; presence
  hiển thị ai đang gõ. Tắt JS: phòng vẫn đọc được theo khối (chỉ không
  realtime).
- **Phòng riêng tư**: nội dung mã hoá theo E2EE (G13) — server chỉ thấy
  ciphertext và metadata tối thiểu; dump DB không đọc được nội dung.
- **Thông báo** gộp vào hệ thống hiện có (badge, email).

## Soạn thảo Markdown cộng tác

- Mở preview của tệp `.md` → **Soạn thảo**: trình soạn dạng hai ô
  (soạn | xem), **tự lưu 2 giây**, mỗi lần lưu là một version tệp như G5.
- **CRDT Rust thuần** (chèn / xoá / nhảy con trỏ): hội tụ không phụ thuộc
  thứ tự mạng; hai trình duyệt soạn cùng tệp hội tụ trong ~1 giây; con trỏ
  và lựa chọn của người khác hiển thị màu riêng qua presence.
- **Mất kết nối lâu**: tự tải lại và hoà lại — không bao giờ mất chữ người
  dùng đang gõ.
- **Tệp riêng tư**: soạn thảo vẫn chạy trên client đã mở khoá; những gì
  lên server vẫn là ciphertext.
- Xuất `.md` nguyên văn khi tải về; CSP giữ nguyên — **không chạy script
  từ nội dung**. Tắt JS: tệp vẫn xem được, chỉ không soạn thảo được.

## Kiểm tra

`./scripts/smoke_2_0.sh` chạy đủ smoke G14 + G15: nhắn tin realtime dưới
1 giây, presence đúng người đang gõ, phòng riêng tư dump không đọc được,
tìm kiếm không lộ phòng không có quyền; soạn thảo hai trình duyệt hội tụ
không mất ký tự, tắt JS vẫn xem được tệp.
