# Xử lý sự cố

## Lỗi 503 ở /health/ready

Kiểm tra cả ba mục `checks` trong JSON trả về:

- `database:false` — PostgreSQL chết hoặc sai `DATABASE_URL`: `docker compose logs db`, thử `pg_isready`.
- `migrations:false` — DB thiếu extension `citext`/`pg_trgm`, hoặc user không đủ quyền CREATE. Vào psql tạo lại.
- `storage:false` — `ZB_STORAGE_DIR` không ghi được (quyền, đầy đĩa), hoặc bucket S3 sai key. Thư mục con `data/storage` không tồn tại sẽ được tự tạo; lỗi khác thì thủ công.

## Đăng nhập không được

1. Cookie bị chặn — thử tab riêng tư.
2. "Quá nhiều lần thử" — rate limit 10 lần / 5 phút theo IP; chờ hết cửa sổ.
3. Tài khoản bị vô hiệu bởi admin — dấu hiệu: trang vẫn nhận form nhưng báo thông tin không đúng; admin xem mục Thành viên.

## Tệp lớn upload thất bại

- Giới hạn mặc định một lần upload qua API là 512 MB (đổi `ZB_UPLOAD_MAX_MB`); trên ngưỡng đó dùng API chia khối (chunked) — app tự chuyển khi chạy từ trình duyệt.
- Sau reverse proxy: tăng `client_max_body_size` (nginx) tương ứng.

## Quên mật khẩu chủ sở hữu

Không có reset qua email (1.0 không có SMTP). Cách phục hồi:

```bash
# tạo chủ sở hữu mới tạm để vào được hệ thống
psql $DATABASE_URL -c "delete from sessions;"
# nếu cần đòi lại quyền owner cho một tài khoản khác:
psql $DATABASE_URL -c "insert into user_roles (user_id, role_id)
  select u.id, r.id from users u, roles r where u.username='ten' and r.key='owner';"
```

## Webhook không chạy

Trang webhook hiển thị "Tắt tạm" sau 10 lần thử lại hỏng liên tiếp. Sửa URL của
bạn rồi bấm Kích hoạt lại. Lịch thử lại: 15s → 1m → 5m → 15m → 1h.

## Phiên "hết hạn" liên tục

`ZB_SESSION_IDLE_MINUTES` quá thấp, hoặc đồng hồ DB lệch. Đảm bảo NTP chạy trên
máy chủ; phiên so với `now()` của PostgreSQL, không phải giờ app.

## Không xem được ảnh thumbnail

Worker sinh thumbnail trượt (tệp hỏng / định dạng lạ). Thư mục `thumbs/` có thể
xoá toàn bộ — sẽ sinh lại khi truy cập; nội dung gốc vẫn ở `blobs/`.
