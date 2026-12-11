# ZentBase — Runbook nâng cấp binary (G11)

ZentBase nâng cấp theo mô hình **dừng ngắn + migrate tự động**: server mới
chạy migration ngay khi khởi động (`sqlx::migrate!` trong `main.rs`), nên cửa
sổ downtime chỉ bằng thời gian dừng — bật lại là dùng ngay.

## Trình tự nâng cấp (docker compose)

```bash
# 1. Sao lưu trước khi đụng vào — bản sao lưu chạy tốt thì mới tiếp tục.
./scripts/backup.sh /var/backups/zentbase/pre-upgrade

# 2. Dừng server (nhận hết request đang xử lý rồi tắt process).
docker compose stop app

# 3. Đổi tag / rebuild và bật lại: binary mới migrate schema khi khởi động.
docker compose build app      # hoặc đổi tag image rồi docker compose pull app
docker compose up -d app

# 4. Kiểm tra sâu: DB + migration mới nhất đã áp + storage đọc ghi được.
curl -fsS http://127.0.0.1:8080/health/ready
# mong đợi: {"status":"ready","checks":{"database":true,"migrations":true,"storage":true}}

# 5. Soi nhanh một số endpoint chính.
curl -fsS http://127.0.0.1:8080/health
curl -fsS -H "Authorization: Bearer $ZB_METRICS_TOKEN" http://127.0.0.1:8080/metrics | head
```

`/health/ready` trả `migrations: false` khi DB còn thiếu migration mới — tức
binary đang chạy khác đời DB; chỉ xảy ra khi quá trình bước 3 không dùng
binary mới thật (kiểm tra lại tag / image id).

## Downtime là bao lâu?

Toàn bộ thời gian dừng = thời gian `docker compose stop` + `up -d`:
migration của ZentBase toàn phần DDL nhỏ (thêm cột, tạo bảng, tạo chỉ mục),
chạy dưới một giây cho các milestone G1–G11 trên DB vài trăm MB. Cửa sổ nên
chọn giờ thấp điểm (2–3h sáng) ngay sau cron sao lưu.

## Lùi phiên bản (rollback)

- **Lùi binary, giữ DB**: chỉ được khi binary cũ không cần schema mới. Vì
  migration chỉ tiến, luôn chạy binary ĐỜI SAU cùng DB — lùi binary về đời cũ
  hơn migration cuối là không hỗ trợ.
- **Lùi cả DB**: khôi phục từ bản `pre-upgrade` ở bước 1 theo
  `docs/backup.md`. Thời gian rollback = thời gian restore (đo trước bằng
  drill). Đây là lý do bước 1 là bắt buộc.

## Checklist nhanh mỗi lần nâng cấp

1. ✅ Bản sao lưu `pre-upgrade` đã tạo và file không rỗng.
2. ✅ `docker compose stop app` xong.
3. ✅ Image mới (tag mới, không `latest` trong chạy thật).
4. ✅ `/health/ready` = ready sau khi bật.
5. ✅ Quan sát `/metrics` và log JSON (`ZB_LOG_FORMAT=json`) 15 phút đầu:
   tỉ lệ 5xx, độ trễ p95, lỗi migration.
6. ✅ Nếu có vấn đề: dừng app, khôi phục `pre-upgrade`, bật lại, báo người dùng.
