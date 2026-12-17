# ZentBase

Nền tảng tự host hợp nhất **quản lý tệp** (hướng Nextcloud) và **quản lý dữ liệu có cấu trúc** (hướng NocoDB) trong một ứng dụng Rust duy nhất: một binary, một giao diện, một hệ phân quyền.

> **2.0 đã phát hành** theo [ROADMAP.md](ROADMAP.md) — mọi giai đoạn G0–G20 đóng đủ tiêu chí nghiệm thu. Mới ở 2.0: mã hoá đầu-cuối (E2EE) cho không gian riêng tư, chat nội bộ, soạn thảo Markdown cộng tác realtime, dashboard & báo cáo định kỳ, tự động hoá & phê duyệt, chia sẻ liên máy chủ (federation), hệ plugin giao diện + backend. Xem [docs/upgrade-2.md](docs/upgrade-2.md) để nâng từ 1.x, [docs/setup.md](docs/setup.md) để dựng trong một buổi chiều, và [/compare](http://localhost:8080/compare) nếu bạn mới.

## Công nghệ

| Thành phần | Phiên bản |
| --- | --- |
| Rust | 1.100.0 |
| Axum | 0.8.9 |
| SQLx | 0.9.0 |
| Askama | 0.16.1 |
| HTMX | 4.0.0 |
| PostgreSQL | 18.6 |
| Alpine.js (bản CSP) | 3.17.4 |
| Nền triển khai | Alpine Linux 3.17.4 |

Giao diện render phía server với Askama; tương tác client dùng HTMX cho partial và Alpine.js (bản CSP — không unsafe-eval) cho trạng thái UI. Không SPA. Đăng nhập bằng tên người dùng / email + mật khẩu (băm Argon2id), phiên lưu trong PostgreSQL; phân quyền RBAC hai tầng nằm ở giai đoạn G2 của lộ trình.

## Chạy nhanh

```bash
cp .env.example .env    # chỉnh lại thông tin nếu cần
docker compose up --build
```

Mở `http://localhost:8080`. Migration SQLx chạy tự động khi binary khởi động; dữ liệu PostgreSQL nằm trong volume `db-data`.

## Chạy khi phát triển

```bash
cp .env.example .env    # trỏ DATABASE_URL về PostgreSQL cục bộ của bạn
cargo run
```

Yêu cầu: Rust 1.100.0 (`rustup` sẽ tự đọc `rust-toolchain.toml`) và một PostgreSQL ≥ 15. Truy vấn dùng thời gian chạy nên không cần `DATABASE_URL` lúc biên dịch.

## Cấu hình

| Biến môi trường | Mặc định | Ghi chú |
| --- | --- | --- |
| `DATABASE_URL` | — (bắt buộc) | Chuỗi kết nối PostgreSQL |
| `ZB_LISTEN_ADDR` | `0.0.0.0:8080` | Địa chỉ và cổng lắng nghe |
| `ZB_DB_MAX_CONNECTIONS` | `10` | Giới hạn kết nối trong pool |
| `ZB_SESSION_TTL_HOURS` | `336` (14 ngày) | Tuổi thọ phiên đăng nhập, gia hạn trượt theo hoạt động |
| `ZB_SECURE_COOKIES` | `false` | Bật cờ `Secure` cho cookie phiên khi chạy HTTPS |
| `RUST_LOG` | `zentbase=info,tower_http=info` | Mức log (tracing) |

## Cấu trúc thư mục

```
src/           mã nguồn Rust (Axum + SQLx + Askama)
templates/     mẫu Askama, render phía server
static/        CSS, htmx 4.0.0, Alpine.js 3.17.4 (CSP build) và tài sản tĩnh khác
migrations/    migration SQLx, chạy tự động khi khởi động
docs/          tài liệu nội bộ (design system…)
.github/       CI kiểm tra fmt / build / test
```

## Kiểm tra

```bash
cargo fmt --check
cargo test
./scripts/smoke_2_0.sh   # smoke trọn gói 2.0 (G13–G19 + nâng cấp 1.x) trên DB riêng
```
