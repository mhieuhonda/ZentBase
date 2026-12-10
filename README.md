# ZentBase

Nền tảng tự host hợp nhất **quản lý tệp** (hướng Nextcloud) và **quản lý dữ liệu có cấu trúc** (hướng NocoDB) trong một ứng dụng Rust duy nhất: một binary, một giao diện, một hệ phân quyền.

> ⚠️ Dự án đang ở giai đoạn nền móng. Lộ trình đầy đủ nằm trong [ROADMAP.md](ROADMAP.md).

## Công nghệ

| Thành phần | Phiên bản |
| --- | --- |
| Rust | 1.100.0 |
| Axum | 0.8.9 |
| SQLx | 0.9.0 |
| Askama | 0.16.1 |
| HTMX | 4.0.0 |
| PostgreSQL | 18.6 |
| Nền triển khai | Alpine 3.17.4 |

Giao diện render phía server với Askama + HTMX, không framework SPA. Đăng nhập chỉ qua Google (OAuth 2.0 / OIDC) — đang được tích hợp theo giai đoạn G1 của lộ trình, phân quyền RBAC hai tầng nằm ở G2.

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

Yêu cầu: Rust 1.100.0 (`rustup` sẽ tự đọc `rust-toolchain.toml`) và một PostgreSQL 18.6. Truy vấn dùng thời gian chạy nên không cần `DATABASE_URL` lúc biên dịch.

## Cấu hình

| Biến môi trường | Mặc định | Ghi chú |
| --- | --- | --- |
| `DATABASE_URL` | — (bắt buộc) | Chuỗi kết nối PostgreSQL |
| `ZB_LISTEN_ADDR` | `0.0.0.0:8080` | Địa chỉ và cổng lắng nghe |
| `ZB_DB_MAX_CONNECTIONS` | `10` | Giới hạn kết nối trong pool |
| `RUST_LOG` | `zentbase=info,tower_http=info` | Mức log (tracing) |
| `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET` | — | Dùng từ giai đoạn G1 |

## Cấu trúc thư mục

```
src/           mã nguồn Rust (Axum + SQLx + Askama)
templates/     mẫu Askama, render phía server
static/        CSS, htmx 4.0.0 và tài sản tĩnh khác
migrations/    migration SQLx, chạy tự động khi khởi động
.github/       CI kiểm tra fmt / build / test
```

## Kiểm tra

```bash
cargo fmt --check
cargo test
```
