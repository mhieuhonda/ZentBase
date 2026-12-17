# Cài đặt ZentBase từ số không

Hướng dẫn này dành cho người mới: dựng trọn hệ thống trong một buổi chiều, không
cần hỏi gì thêm. Mọi lệnh đã kiểm chứng trên Debian 12+ / Ubuntu 22.04+.

## Yêu cầu

- Docker Engine 24+ và docker compose v2 (cách cài chính thức: docs.docker.com)
- 2 GB RAM trở lên; ổ đĩa còn ≥ 10 GB
- Cổng 8080 trống (đổi được)

## Dựng bằng docker compose (khuyên dùng)

```bash
git clone https://github.com/mhieuhonda/ZentBase.git
cd ZentBase
cp .env.example .env          # xem bảng biến bên dưới, chỉnh nếu cần
docker compose up -d --build
```

Lần đầu build mất 5–15 phút (biên dịch Rust). Xong mở `http://may:8080`.

- Tài khoản đầu tiên đăng ký qua trang Đăng ký là **Chủ sở hữu** (owner).
- Migration chạy tự động khi binary khởi động; không cần bước SQL tay.
- Đổi mật khẩu DB trong `.env` trước khi lên mạng thật.

## Không dùng Docker (binary trực tiếp)

Cần Rust 1.100 (rustup), PostgreSQL ≥ 15 với phần mở rộng citext + pg_trgm:

```bash
createdb zentbase
psql zentbase -c 'create extension if not exists citext; create extension if not exists pg_trgm;'
cargo build --release
ZB_LISTEN_ADDR=0.0.0.0:8080 DATABASE_URL=postgres://user:pass@localhost/zentbase \
  ZB_STORAGE_DIR=/var/lib/zentbase ./target/release/zentbase
```

## Biến cấu hình

| Biến | Mặc định | Ý nghĩa |
| --- | --- | --- |
| `DATABASE_URL` | bắt buộc | chuỗi kết nối PostgreSQL |
| `ZB_LISTEN_ADDR` | 0.0.0.0:8080 | địa chỉ lắng nghe |
| `ZB_STORAGE` | local | local / s3 |
| `ZB_STORAGE_DIR` | data/storage | gốc kho tệp khi local |
| `ZB_SESSION_TTL_HOURS` | 336 | tuổi phiên (giờ) |
| `ZB_SESSION_IDLE_MINUTES` | 720 | hết hạn không hoạt động |
| `ZB_FILE_QUOTA_MB` | 10240 | hạn mức mỗi người (MB) |
| `ZB_METRICS_TOKEN` | trống | Bearer cho /metrics; trống = chỉ loopback |
| `ZB_TRUSTED_PROXIES` | trống | IP/CIDR của reverse proxy được tin khi đọc `X-Forwarded-For`; trống = loopback + mạng riêng. Proxy trên địa chỉ công cộng (CDN) phải khai báo, nếu không mọi request bị tính là cùng một IP |
| `ZB_LOG_FORMAT` | text | json cho stack thu thập log |

Toàn bộ còn lại: xem `.env.example` có chú thích từng dòng.

## Dữ liệu mẫu

```bash
python3 scripts/demo_data.py http://may:8080 demo mat-khau
```

Script sinh base "Kho demo" 40 bản ghi, phòng chat nhóm "Văn phòng demo" +
kênh `#kho-hang` gắn base kèm tin nhắn, rule tự động hoá mẫu, và tệp cấu
hình plugin mẫu `scripts/plugins.demo.json` (khai báo qua `ZB_PLUGINS_FILE`
rồi khởi động lại — xem `docs/plugins.md`). Muốn thư mục riêng tư mẫu thì
tạo rồi bật E2EE theo `docs/e2ee.md`.

## Kiểm tra sau cài đặt

```bash
curl -s http://may:8080/health/ready | jq    # phải "status":"ready"
./scripts/smoke_2_0.sh                        # smoke trọn gói 2.0 (G13–G19 + nâng cấp 1.x)
```

`smoke_2_0.sh` tự dựng database riêng (`zentbase_2_0`), chạy bảy giai đoạn
2.0 rồi bài nâng cấp thật 1.x → 2.0 — không đụng database đang chạy nếu đặt
`ZB_DB_URL` riêng; cần PostgreSQL ở 127.0.0.1:5432 với role `postgres`.

## Nâng cấp từ 1.x

Xem `docs/upgrade-2.md` — quy trình giống nâng cấp binary thường: sao lưu,
đổi tag, bật lại; migration 0012–0018 tự chạy khi khởi động đầu tiên.

## Troubleshooting nhanh

| Hiện tượng | Nguyên nhân thường gặp | Xử lý |
| --- | --- | --- |
| /health/ready 503, database:false | DB chưa sẵn / sai mật khẩu | `docker compose logs db` |
| 503 migrations:false | thiếu citext / pg_trgm | tạo extension như trên |
| 503 storage:false | thư mục không ghi được | kiểm tra quyền ZB_STORAGE_DIR |
| Trang trắng sau nâng cấp | cache trình duyệt | xoá cache + cookie |
