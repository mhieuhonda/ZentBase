# Nâng cấp ZentBase 1.x → 2.0

Runbook này dành cho người đang chạy 1.x và muốn lên 2.0: cấu trúc dữ liệu
như thế nào, những gì đổi, trình tự nâng cấp từng bước, và cách xử lý E2EE.
Nguyên tắc xuyên suốt của 2.0: **nâng cấp không mất dữ liệu, không mất cấu
hình người dùng, và không tính năng nào bắt người dùng tắt E2EE mới dùng được.**

## 2.0 thêm gì so với 1.x

| Tính năng | Bước dùng |
| --- | --- |
| E2EE cho thư mục tệp riêng và base riêng (G13) | tuỳ chọn từng người dùng — xem `docs/e2ee.md` |
| Chat nội bộ kèm phòng riêng tư (G14) | dùng ngay sau nâng cấp |
| Soạn thảo Markdown cộng tác realtime (G15) | mở preview tệp `.md` → "Soạn thảo" |
| Dashboard & báo cáo định kỳ (G16) | trong từng base, xem `docs/dashboards.md` |
| Tự động hoá & luồng phê duyệt (G17) | `/app/automation`, xem `docs/automation.md` |
| Chia sẻ liên máy chủ federation (G18) | `docs/federation.md` |
| Hệ plugin giao diện + backend (G19) | `docs/plugins.md` |

E2EE **tắt mặc định** ở 2.0: mọi không gian cũ sau nâng cấp vẫn cleartext
như 1.x; người dùng nào muốn tự bật cho thư mục / base riêng của mình thì làm
theo `docs/e2ee.md`. Không ai bị ép, và không ai bị đổi.

## Cấu trúc dữ liệu: chỉ thêm, không phá

Migration của 2.0 toàn phần DDL **chỉ thêm** — bảng mới (E2EE, chat, soạn
thảo, dashboard, automation, federation, plugin) và cột thêm vào bảng cũ:
không đổi cột, không đổi kiểu, không dời dữ liệu. Schema 1.x là tiền tố đúng
của schema 2.0, nên binary 2.0 nâng cấp trực tiếp trên DB 1.x bằng chính
cơ chế sẵn có: `sqlx::migrate!` chạy phần còn thiếu khi khởi động, không cần
bước SQL tay.

Chuỗi migration giữa hai bản (từ 0011, bản cuối của 1.0):

```
0012_e2ee  0013_chat  0014_docs  0015_dashboards  0016_automation
0017_federation  0018_plugins
```

Mọi thứ 1.x vẫn đọc được nguyên vẹn sau nâng cấp: người dùng, phiên, vai và
phân quyền, base / bảng / bản ghi, kho tệp và phiên bản tệp, ghi chú, lịch,
tìm kiếm, token API, webhook, audit log.

## Trình tự nâng cấp

Giống y hệt runbook nâng cấp binary thường (`docs/upgrade.md`) — 2.0 không
đòi quy trình mới:

```bash
# 1. Sao lưu trước khi đụng vào — bắt buộc, như mọi lần nâng cấp.
./scripts/backup.sh /var/backups/zentbase/pre-2.0

# 2. Dừng server.
docker compose stop app

# 3. Đổi lên image 2.0 (tag v2, không dùng latest) rồi bật lại.
docker compose pull app        # hoặc sửa tag rồi pull
docker compose up -d app
#    (build từ nguồn: docker compose up -d --build app)

# 4. Kiểm tra sau nâng cấp.
curl -fsS http://127.0.0.1:8080/health/ready
#    mong đợi: {"status":"ready",...,"migrations":true}
```

Migration 0012–0018 chạy trong đúng một lần khởi động đầu tiên — vài giây với
DB cỡ vài trăm MB (toàn DDL nhỏ). Từ lần khởi động sau schema đã kịp, không
chạy lại.

## Kiểm tra nâng cấp đã lành

Ngoài `/health/ready`, bốn mảng dễ vỡ nhất nên sờ tay vào ngay sau nâng cấp:

1. **Đăng nhập phiên cũ**: mở tab cũ còn cookie — phiên nằm trong DB, nâng
   cấp không đụng bảng `sessions`, cookie cũ phải vào thẳng `/app`.
2. **Dữ liệu 1.x**: mở một base có nhiều bản ghi, một thư mục tệp có tệp
   thật, tải một tệp xuống — nội dung phải đúng từng byte.
3. **Token API cũ**: gọi một endpoint `/api/v1` bằng token tạo từ thời 1.x —
   bảng `api_tokens` không đổi.
4. **Tìm kiếm**: gõ một từ khoá biết chắc có từ trước — FTS và trigram sống
   trong DB, nâng cấp không đánh rơi chỉ mục.

Chạy trọn bộ smoke 2.0 (`./scripts/smoke_2_0.sh`) nếu muốn quét cả bảy mảng
mới sau khi nâng cấp — script này chính là bài kiểm tra nghiệm thu 2.0.

## E2EE qua hai lần nâng cấp

- 1.x không có E2EE → 2.0: không có gì phải làm. Không gian mới muốn bật
  E2EE phải tạo sau khi đã có khoá thiết bị — người dùng vào `/app/keys`.
- 2.0 → 2.0.x (bản vá): khoá thiết bị nằm trong IndexedDB của trình duyệt,
  DEK bọc nằm trong DB — cả hai bên nâng cấp không đụng tới. Hạ về 1.x sau
  khi đã bật E2EE thì các bảng E2EE không được 1.x hiểu — nội dung thường
  vẫn nguyên, còn không gian E2EE phải mở bằng binary 2.0 trở đi.

Lưu ý duy nhất cần biết: **khoá không nằm trong DB và không nằm trong backup
máy chủ**. Nâng cấp không bao giờ mất khoá (DB không bị thay cột), nhưng nếu
người dùng xoá IndexedDB trình duyệt mà không giữ bản sao lưu khoá thì nội
dung E2EE mất — đây là bản chất của mã hoá đầu-cuối, không phải lỗi nâng cấp.
Xem `docs/e2ee.md` mục "Sao lưu khoá" và cảnh báo ở `docs/backup.md`.

## Câu hỏi thường gặp khi nâng cấp

**Phải đổi cấu hình `.env` không?** Không bắt buộc. 2.0 thêm biến mới
(`ZB_UI_*` cho plugin giao diện, `ZB_PLUGINS_FILE` cho plugin backend,
`ZB_PUBLIC_URL` cho federation, `ZB_SMTP_*` cho báo cáo email) — tất cả đều
có mặc định tắt / trống, hệ thống chạy y như 1.x nếu không khai báo.

**Phải nâng PostgreSQL không?** Không. 2.0 vẫn chỉ cần PostgreSQL ≥ 15 như
1.0 (bản phát hành tham chiếu dùng 18.6). Chỉ cần hai extension cũ
`citext` + `pg_trgm` như lúc cài.

**Rollback về 1.x được không?** Được — vì migration chỉ thêm. Khôi phục từ
bản `pre-2.0` của bước 1 theo `docs/backup.md` (dump + tarball cùng mốc
giờ) rồi bật binary 1.x. Không gian E2EE nếu đã bật thì không đọc được bởi
1.x — giữ lại binary 2.0 cho tới khi không còn không gian E2EE nào.

**Phòng chat cũ / rule cũ có bị đổi gì sau nâng cấp tiếp không?** Không —
chat, dashboard, automation đều là bảng mới, các lần nâng cấp sau theo đúng
nguyên tắc "chỉ thêm" như 2.0.
