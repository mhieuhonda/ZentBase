# ZentBase — Tài liệu hiệu năng (G10)

Tài liệu này là nguồn sự thật cho các con số hiệu năng của hệ thống. Nguyên tắc
của G10: **đo được chứ không cảm tính** — mọi cải tiến phải có số liệu trước và
sau, và mỗi bản phát hành lớn phải đo lại baseline p95 rồi ghi vào đây.

## Cách đo

```bash
# Yêu cầu: server đã chạy (mặc định http://127.0.0.1:8080), python3 với
# psycopg2-binary và requests; DB truy cập được qua ZB_DB_URL (mặc định
# postgres://zentbase:zentbase@127.0.0.1:5432/zentbase).
python3 scripts/bench_g10.py
```

Script tự chuẩn bị dữ liệu (một base với bảng 10.000 bản ghi nạp bằng `COPY`,
một tệp PNG, một ghi chú, một sự kiện), chạy 3 lần làm nóng rồi đo 20 lần mỗi
thao tác, in ra bảng p50 / p95 / max theo mili-giây kèm ngưỡng và kết luận
ĐẠT / KHÔNG ĐẠT (exit code khác 0 khi có ngưỡng bị vượt).

Ngưỡng p95 đã chốt:

| Nhóm | Ngưỡng | Lý do |
| --- | --- | --- |
| Trang đầy đủ (grid, tệp, ghi chú, lịch) | ≤ 250 ms | Trang phải cảm giác tức thì trên mạng nội bộ |
| Khối grid (rows fragment, cuộn) | ≤ 150 ms | Kế thừa ngưỡng phân trang của G3 (150 ms) |
| Tìm kiếm toàn cục (API + trang) | ≤ 250 ms | Tìm phải nhanh hơn người dùng gõ từ khoá mới |
| Phản hồi 304 (ETag) | ≤ 50 ms | 304 không tải lại nội dung, chỉ đi vòng tay bắt |

## Baseline hiện tại

Đo trên môi trường phát triển local (một máy, server + PostgreSQL 18.6 cùng
host, không có độ trễ mạng), ngày **2026-12-17** (bản 2.0 — G20), 10.000 bản ghi:

| Thao tác | p50 (ms) | p95 (ms) | max (ms) | Kết quả |
| --- | --- | --- | --- | --- |
| Trang grid (khối đầu render sẵn) | 7 | 7 | 8 | ĐẠT |
| Khối grid đầu (rows fragment) | 5 | 5 | 5 | ĐẠT |
| Cuộn sâu (khối kế tiếp) | 12 | 14 | 14 | ĐẠT |
| Tìm toàn cục qua API | 8 | 11 | 31 | ĐẠT |
| Trang tìm toàn cục | 8 | 8 | 9 | ĐẠT |
| Trang Tệp | 2 | 2 | 3 | ĐẠT |
| Trang Ghi chú | 1 | 1 | 2 | ĐẠT |
| Trang Lịch | 1 | 1 | 2 | ĐẠT |
| Tĩnh CSS (ETag → 304) | 1 | 42 | 42 | ĐẠT |
| Thumbnail (ETag → 304) | 1 | 1 | 2 | ĐẠT |

Nhận xét từ baseline đo lại cho 2.0 (G20):

- Không thao tác nào lệch đáng kể so với baseline 1.0: cùng quy mô 10k bản
  ghi, bảy giai đoạn 2.0 (E2EE, chat, soạn thảo, dashboard, tự động hoá,
  federation, plugin) thêm bảng mới và worker nền mà không kéo thời gian
  phản hồi của các trang chính — đúng chủ ý "realtime hub dùng chung, không
  dựng kênh riêng" của ROADMAP.
- Grid 10 nghìn dòng vẫn cuộn theo khối 50 dòng (HTMX + cursor keyset);
  tìm toàn cục vẫn quét qua chỉ mục; 304 gần như miễn phí.

**Quy trình mỗi bản phát hành lớn (G-milestone hoặc release):** chạy lại
`scripts/bench_g10.py` trên máy chuẩn, thêm một bảng baseline mới kèm ngày
đo ngay dưới đây, ghi rõ sự thay đổi đáng kể so với bản trước:

```
| Ngày | Phiên bản / commit | Ghi chú |
| --- | --- | --- |
| 2026-12-11 | G10 | Baseline đầu tiên, server local 10k bản ghi |
| 2026-12-17 | 2.0 (G20) | Đo lại trước phát hành 2.0 — mọi ngưỡng giữ nguyên, không thao tác nào suy giảm |
```

## Kiểm toán phân trang — không dùng OFFSET sâu

Rà soát phân trang khi đóng G10 còn phát hiện và sửa một lỗi thật của G3:
điều kiện con trỏ của `list_records` bị phủ định (`not (…)`) nên trang sau trả
lại chính các dòng đã thấy; đã sửa thành giữ nguyên chuỗi so sánh (tách hàm
`cursor_chain` riêng kèm unit test `cursor_condition_keeps_rows_after_the_pointer`
khoá chặt hướng so sánh) và bổ sung kiểm thử smoke đi qua nhiều trang không
lặp dòng — cả API lẫn grid.

Toàn bộ SQL của `src/` được rà tự động bằng unit test
`data::g4_filter_tests::khong_con_truy_van_bo_sau` (chạy trong `cargo test`
ở CI): mọi dòng nguồn chứa từ khoá phân trang "bỏ sau N dòng" của SQL đều làm
test fail — ai thêm OFFSET vào bất kỳ đâu sẽ hỏng build.

Tình trạng các danh sách chính:

| Danh sách | Kiểu phân trang |
| --- | --- |
| Bản ghi của bảng (API + grid) | Cursor keyset (giá trị sắp xếp + id), ổn định với khóa phụ id |
| Bản ghi theo dạng xem | Cùng cursor keyset với cấu hình sắp xếp của view |
| Audit log (web) | Cursor theo id giảm dần, nạp N+1 dòng để biết còn trang sau |
| Tìm kiếm toàn cục | Giới hạn mỗi loại (bản ghi / tệp / ghi chú / sự kiện) — là gợi ý điều hướng, không phân trang sâu |
| Tệp trong thư mục, ghi chú, thông báo | Giới hạn cố định (danh sách ngắn theo bản chất), không có trang sâu |

Danh sách cố định giới hạn (không cursor) là chủ ý: số dòng hiển thị có trần
trên rõ ràng (thí dụ ghi chú 200 dòng, tìm nhanh tệp 100 dòng) nên không thể
trượt sâu vô hạn theo OFFSET.

## Cache trong G10

Ba cơ chế, đều đo được bằng header / số liệu trên:

1. **ETag tài nguyên tĩnh** — middleware bọc `/static`: ETag mạnh ghép từ
   Last-Modified + Content-Length của `ServeDir`, `Cache-Control: public,
   max-age=86400`; client gửi lại `If-None-Match` sẽ nhận 304 không tốn băng
   thông.
2. **ETag blob tệp** — preview / thumbnail / tải xuống mang ETag từ checksum
   sha256 của blob (`Cache-Control: private`); cùng checksum là cùng byte nên
   304 luôn an toàn, kể cả khi đổi phiên bản tệp (checksum đổi → ETag đổi).
3. **Cache metadata nóng trong process** — quyền toàn cục (truy vấn ở mọi
   request qua `CurrentUser`) và schema bảng (đọc ở mọi thao tác grid) nằm
   trong `MetaCache` với TTL 5 giây; các handler đổi vai (admin đổi vai, nhận
   lời mời) và handler đổi cấu trúc bảng (thêm / xoá trường, đổi tên, xoá
   bảng) huỷ ghi ngay để hiệu lực tức thì. Cache là của một process đơn;
   nếu sau này tách nhiều node thì hạ TTL hoặc bỏ.

## Kiểm thử hiệu năng

- `scripts/bench_g10.py` — baseline p95 (mục Cách đo ở trên).
- `scripts/bench_100k.py` — ngưỡng G3: 100 nghìn bản ghi, phân trang cursor
  trả lời dưới 150 ms.
- `scripts/smoke_g10.sh` — smoke test tính năng G10: tìm kiếm toàn cục đủ
  bốn loại, không lộ kết quả vượt quyền, ETag 304, cuộn grid 10 nghìn dòng,
  phân trang cursor không lặp dòng.
