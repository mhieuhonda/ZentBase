# ZentBase — Runbook sao lưu / khôi phục (G11)

Tài liệu này là nguồn sự thật cho việc sao lưu và khôi phục ZentBase. Bài tập
khôi phục ở cuối **đã chạy thật** — mọi bước và thời gian ghi lại từ lần chạy
gần nhất; chạy lại bằng `scripts/g11_restore_drill.sh` để có số liệu của môi
trường mình.

## Cần sao lưu những gì

ZentBase gồm đúng hai mảnh dữ liệu — metadata nằm trọn trong PostgreSQL:

| Mảnh | Nội dung | Công cụ |
| --- | --- | --- |
| PostgreSQL | Người dùng, phiên, quyền, base / bảng / bản ghi (các bảng vật lý `rec_*`), chỉ mục tệp, refcount blob, bình luận, webhook, API token, audit log | `pg_dump` định dạng custom (nén sẵn) |
| Thư mục kho tệp | `blobs/` (nội dung tệp theo checksum) + `thumbs/` (thumbnail sinh sẵn; mất thì sinh lại được nhưng tốn CPU) | `tar -czf` toàn bộ thư mục gốc |

Chạy S3 (`ZB_STORAGE=s3`) thì thay mảnh thứ hai bằng versioning / replication
của bucket — nguyên tắc vẫn là: DB + nội dung blob.

## Sao lưu định kỳ

```bash
./scripts/backup.sh /var/backups/zentbase
# Đặt ZB_DB_URL và ZB_STORAGE_DIR nếu khác mặc định docker-compose.
```

Cron hằng ngày lúc 2:00 giữ 14 bản gần nhất (ví dụ cho `/etc/cron.d/zentbase`):

```
0 2 * * * zentbase cd /app && ./scripts/backup.sh /var/backups/zentbase \
  && ls -1t /var/backups/zentbase/zb-*-db.dump | tail -n +15 | xargs -r rm \
  && ls -1t /var/backups/zentbase/zb-*-storage.tar.gz | tail -n +15 | xargs -r rm
```

Mục tiêu RPO: **24 giờ** với cron hằng ngày — mất tối đa một ngày công việc.
Môi trường đông hoạt động nên cân nhắc WAL archiving (`pg_basebackup` +
`archive_command`) để hạ RPO xuống phút; hiện chưa cần cho quy mô 1.0.

## Khôi phục

```bash
# 0. DỪNG server — bắt buộc: process đang chạy sẽ giữ kết nối và ghi đè
#    dữ liệu vừa khôi phục.
docker compose stop app          # hoặc systemctl stop zentbase

# 1. Khôi phục (script tự cảnh báo 5 giây; --yes để bỏ qua):
./scripts/restore.sh /var/backups/zentbase/zb-<mốc giờ>-db.dump \
                     /var/backups/zentbase/zb-<mốc giờ>-storage.tar.gz

# 2. Bật lại server — migration tự chạy phần còn thiếu (nếu dump cũ hơn binary)
#    rồi kiểm tra trạng thái sâu:
docker compose up -d app
curl -fsS http://127.0.0.1:8080/health/ready   # mong đợi {"status":"ready"}
```

Khôi phục về binary CŨ HƠN dump: SQL của migration mới thường không tự lùi —
nếu cần lùi phiên bản binary, khôi phục bằng dump TẠO TỪ binary đời đó.

## Bài tập khôi phục đã chạy (2026-12-11, môi trường local)

`scripts/g11_restore_drill.sh` dựng dữ liệu (500 bản ghi qua COPY, 1 ghi chú,
1 sự kiện, 1 tệp PNG kèm link chia sẻ), sao lưu, **xoá sạch DB + storage**,
rồi khôi phục và kiểm chứng từng phần. Kết quả lần gần nhất (sandbox, server
+ PostgreSQL 18.6 cùng máy):

| Bước | Kết quả |
| --- | --- |
| pg_dump 500 bản ghi + toàn bộ metadata | **0.1 s** (dump 120K) |
| tar kho tệp (1 blob + thumbnails) | **0.0 s** (4 KB) |
| `drop database` + dựng lại + `pg_restore -j 4` | **0.2 s** |
| giải nén kho tệp về vị trí cũ | **0.0 s** |

Kiểm chứng sau khôi phục — 7/7 ĐẠT:

1. Đăng nhập bằng cookie **cũ** vẫn hoạt động (phiên nằm trong DB) ✓
2. 500 bản ghi nguyên vẹn, cursor / FTS / index vật lý cùng về (cùng một dump) ✓
3. Tệp khôi phục **đúng từng byte** (`cmp` với bản gốc) ✓
4. Thumbnail sinh lại / trả 200 ✓
5. Ghi chú + FTS khôi phục (tìm theo từ khoá thấy nội dung) ✓
6. Sự kiện lịch khôi phục ✓
7. Link chia sẻ tệp (token trong DB) vẫn mở được ✓

RTO trên môi trường này: **dưới 5 giây** (chủ yếu là thời gian bật lại
process); quy mô dữ liệu thật (GB blob, DB vài trăm MB) sẽ lâu hơn — hãy chạy
drill định kỳ trên bản sao staging để có con số của mình.

## Cảnh báo

- Refcount blob nằm trong DB (`file_blobs`): restore DB và storage KHÔNG
  đồng bộ đời → blob thiếu (DB trỏ checksum không có file) hoặc blob mồ côi
  (chiếm chỗ). Luôn restore CÙNG một cặp dump + tarball của một mốc giờ.
- `restore.sh` xoá sạch dữ liệu hiện tại — không có chế độ "trộn".
- Test sao lưu định kỳ bằng drill ở trên: một bản sao lưu chưa khôi phục
  được thì chưa phải là bản sao lưu.

## Backup không có khoá E2EE (2.0)

Từ 2.0, nội dung trong không gian E2EE nằm **ngoài** bản sao lưu này theo
đúng nghĩa đầu-cuối:

- **Khoá riêng không nằm trong DB, không nằm trong storage** — nằm trong
  IndexedDB của trình duyệt từng thiết bị. Dump + tarball chỉ chứa
  ciphertext và khoá công khai.
- Khôi phục bản backup này lên máy mới: mọi thứ 1.x và không gian thường
  nguyên vẹn; **nội dung E2EE vẫn là ciphertext không đọc được** cho tới khi
  một thiết bị còn khoá mở lại (khoá theo người dùng, không theo máy chủ).
- **Mất hết thiết bị mà không có bản sao lưu khoá** (`/app/keys` → "Tải bản
  sao lưu khoá" — client ghép, không nằm trên server) = mất vĩnh viễn nội
  dung E2EE. Không cửa sau, kể cả quản trị viên; đây là cam kết của 2.0.
- Hướng dẫn sao lưu khoá đúng cách: `docs/e2ee.md` mục "Sao lưu khoá".
