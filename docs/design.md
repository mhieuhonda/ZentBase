# Design system ZentBase — tài liệu tham chiếu

Đây là bộ token và thành phần UI dùng chung cho mọi màn hình. Ghi chú này áp dụng cho
`static/css/app.css` — thêm thành phần mới luôn đi kèm một mục ở đây.

## Token

### Màu (biến CSS trong `:root`)

| Token | Ý nghĩa |
| --- | --- |
| `--bg` | Nền trang — giấy ấm (`#f6f5f1`) |
| `--surface` | Nền thẻ, topbar, ô nhập (`#fffefb`) |
| `--ink` | Chữ chính (`#22211d`) |
| `--muted` | Chữ phụ, nhãn (`#726f65`) |
| `--line` | Đường viền (`#e4e1d7`) |
| `--accent` | Màu nhấn duy nhất — xanh lục đậm (`#0d7a5c`) |
| `--accent-strong` | Nhấn đậm hơn cho hover / avatar chữ |
| `--accent-soft` | Nền nhạt của màu nhấn (hover, badge) |
| `--danger` | Hành động phá huỷ / lỗi (`#b3402f`) |

Dark mode: đổi giá trị token trong `@media (prefers-color-scheme: dark)` — không viết
màu trực tiếp vào thành phần. Ngoại lệ duy nhất: `.btn-primary` giữ chữ đậm trên nền
nhấn ở dark mode (đọc thiết kế trong file CSS).

### Hình dạng và chữ

- `--radius: 12px` cho thẻ, `10px` cho nút/ô nhập, `999px` cho badge/chip.
- `--shadow`: bóng rất nhẹ, chỉ để tách thẻ khỏi nền; không dùng bóng đậm kiểu "floating".
- `--font-sans` (ui-sans-serif, system-ui…) cho toàn bộ UI; `--font-serif` (Georgia)
  chỉ dành cho wordmark "ZentBase" và chữ trong logo.
- Kích thước chữ dùng `clamp()` để co giãn trên điện thoại; không dùng px cứng cho tiêu đề.

## Bố cục

- **Trang công khai** (login, register): bố cục `.login` — căn giữa dọc, brand phía trên
  thẻ, thẻ `min(380px, 100%)` viền trên 3px màu nhấn; ở màn hình ≤380px viền nhấn
  chuyển sang cạnh trái.
- **Ứng dụng**: `.topbar` sticky (brand bên trái, avatar + đăng xuất bên phải) +
  `.container` `max-width: 1060px` căn giữa. Nội dung mỗi trang mở đầu bằng `.page-head`.
- Lưới thẻ: `.grid-cards` — `repeat(auto-fit, minmax(240px, 1fr))`, tự thành một cột
  trên màn hình nhỏ, không cần media query riêng.

## Thành phần

| Lớp | Dùng cho |
| --- | --- |
| `.card` | Thẻ nền; thêm `.pad` khi cần padding nội dung |
| `.btn-primary` | Hành động chính của biểu mẫu (đầy width trong form) |
| `.btn-danger` | Hành động phá huỷ (vd: đăng xuất mọi thiết bị) |
| `.btn-ghost` / `.linklike` | Liên kết hành động nhẹ, nút trông như chữ |
| `.form label > input` | Ô nhập: nhãn đậm phía trên, viền + focus ring màu nhấn |
| `.error` / `.note` / `.hint` | Thông báo lỗi (đỏ nhạt), ghi chú nhấn, gợi ý nhỏ |
| `.badge` / `.badge-accent` | Nhãn trạng thái; `.badge-accent` cho "Thiết bị này" |
| `.table` (+ `.table-wrap`) | Bảng dữ liệu; `.table-wrap` cho cuộn ngang trên mobile |
| `.kv` | Danh sách thuộc tính hai cột (nhãn muted / giá trị đậm) |
| `.avatar` | Chấm tròn chữ cái đại diện người dùng |
| `.inline-form` | Form nhúng trong dòng (nút đăng xuất ở topbar) |
| `.role-chip` | Chip vai hiện tại ở topbar (dùng lại `.badge`); ẩn trên ≤560px |
| `.topbar-nav` | Nhóm liên kết quản trị ở topbar (Thành viên, Nhật ký), chỉ hiện khi có quyền |
| `.invite-link` | Hộp nền nhạt hiển thị đường link mời vừa tạo (dùng đúng một lần) |
| `.filter-bar` | Hàng bộ lọc của trang audit: nhãn nhỏ phía trên `select` |
| `.row-form` | Form chọn vai đặt trong ô bảng (select + nút Lưu) |

## Thành phần G4 — dạng xem dữ liệu

| Lớp | Dùng cho |
| --- | --- |
| `.view-tabs` / `.view-tab` (+ `.active`) / `.view-new` | Hàng tab dạng xem của một bảng + form thêm view mới |
| `.view-toolbar` | Thanh công cụ của trang view (Cấu hình, Hiển thị, Xuất CSV, chia sẻ, khóa) |
| `.chips` / `.chip` | Tóm tắt bộ lọc – sắp xếp – nhóm đang áp dụng |
| `.grid-table` (+ `.row-compact` / `.row-tall`) | Lưới bản ghi; chiều cao hàng theo tùy chọn người dùng |
| `.cell.editable` / `.cell-form` / `.cell-actions` | Ô sửa trực tiếp qua HTMX (hover nền nhấn, form trong ô) |
| `.group-row` | Hàng tiêu đề nhóm trong grid (nền accent-soft) |
| `.load-more` | Nút "Tải thêm" theo khối (href dự phòng khi JS tắt) |
| `.panel` / `.panel-head` | Panel chi tiết bản ghi trượt từ phải; full-width trên mobile |
| `.kanban` / `.kanban-col` / `.kanban-card` / `.card-label` | Bảng kanban cuộn ngang, thẻ có form chuyển nhóm |
| `.gallery` / `.gallery-card` / `.file-chips` | Thư viện thẻ; chip tên tệp đính kèm |
| `.cal-grid` / `.cal-cell` (+ `.out`, `.today`) / `.cal-event` / `.cal-nav` / `.cal-weekday` | Lịch tháng 7 cột (tuần từ thứ Hai), sự kiện dạng chip |
| `.form-picks` / `.check-row` / `.plain-list` | Chọn trường cho biểu mẫu, ô kiểm, danh sách gọn |
| `.hp-field` | Bẫy honeypot của biểu mẫu công khai (ẩn ngoài màn hình) |
| `.share-banner` / `.brand-mini` | Dải "Chỉ đọc" trên trang chia sẻ công khai |
| `.config-form` | Trình chỉnh cấu hình view: bảng dòng lọc / sắp xếp + các ô chọn |

## Tầng client (G11/G12)

| Thành phần | Vai trò |
| --- | --- |
| `htmx.min.js` 4.0.0 (vendored) | Partial server-render: ô sửa, tải thêm, panel, badge thông báo |
| `alpine.min.js` 3.17.4 — @alpinejs/csp (vendored) | Trạng thái UI: nút chủ đề (`zbTheme`), xác nhận form nguy hiểm (`zbConfirm`), realtime presence + khóa mềm (`zbRealtime`) |
| `static/js/*.js` | Đăng ký component qua `Alpine.data()` trong sự kiện `alpine:init`; CSP chặt (script-src 'self', không unsafe-inline/eval) nên HTML chỉ chứa tên component, không biểu thức tự do |

## Thành phần G5 — kho tệp

| Lớp | Dùng cho |
| --- | --- |
| `.breadcrumbs` | Đường dẫn thư mục hiện tại (đường dẫn điều hướng) |
| `.upload-form` / `.view-new` (dùng lại) | Hàng tải tệp lên / tạo thư mục / tìm kiếm trên trang Tệp |
| `.file-link` / `.folder-link` | Liên kết mở tệp / thư mục trong bảng danh sách |
| `.menu` / `.menu-body` | Menu thao tác "⋯" của mỗi dòng (đổi tên / di chuyển / sao chép / thùng rác), không cần JS |
| `.linklike.danger` | Nút phá huỷ (xoá hẳn, thu hồi) |
| `.share-form` | Form tạo link chia sẻ (hết hạn / mật khẩu / chỉ tải xuống) |
| `.preview-image` / `.preview-frame` / `.preview-text` | Bản xem trước: ảnh (giới hạn chiều cao), PDF (iframe), văn bản (khối cuộn) |
| `.share-folders` | Lưới thư mục trên trang chia sẻ công khai |
| `.card-link` | Thẻ trên dashboard biến thành liên kết (Mở kho tệp) |
| `.share-banner` / `.brand-mini` (dùng lại) | Dải thông báo chia sẻ công khai |

## Thành phần G10 — tìm kiếm toàn cục

| Lớp | Dùng cho |
| --- | --- |
| `.topbar-search` | Ô tìm trên thanh ứng dụng, có mặt ở mọi trang đã đăng nhập; trên điện thoại tự xuống hàng riêng và chiếm hết chiều rộng |
| `.search-form` (mở rộng `.view-new`) | Ô từ khoá lớn hơn trên trang tìm kiếm |
| `.search-hits` | Danh sách kết quả mỗi loại: dòng nào gồm tiêu đề, bối cảnh mờ và nhãn ngày |
| `.hit-title` / `.hit-context` | Liên kết mở tài nguyên và dòng mô tả nơi tìm thấy (base, dung lượng, trích đoạn) |

## Quy tắc

1. Một màu nhấn duy nhất; màu sắc không dùng để trang trí, chỉ để chỉ hướng tương tác.
2. Không gradient, không glassmorphism, không đổ bóng đậm — độ sâu chỉ từ viền và bóng rất nhẹ.
3. Mọi nút và ô nhập phải có trạng thái `:focus-visible` rõ ràng.
4. Bảng luôn nằm trong `.table-wrap`; biểu mẫu luôn một cột nhãn phía trên (không nhãn ngang).
5. Chuyển động chỉ ở mức hover/active 0.15s và bị tắt khi `prefers-reduced-motion`.
6. Mọi màn hình mới phải thử ở 390px (điện thoại), 768px (tablet) và 1280px (desktop).

## Thành phần G14 — chat nội bộ

| Lớp | Thành phần | Vai trò |
| --- | --- | --- |
| Bố cục | `.chat-layout` | Lưới hai cột: sidebar phòng + nội dung phòng; một cột dưới 760px. |
| Sidebar | `.chat-rooms`, `.chat-rooms-list`, `.chat-room-link` | Danh sách phòng kèm badge chưa đọc (`.notif-count` dùng chung), preview tin cuối. |
| Phòng | `.chat-room`, `.chat-room-head`, `.chat-history` | Khung phòng dính chiều cao viewport, lịch sử cuộn độc lập. |
| Tin nhắn | `.chat-msg` (`.mine`), `.chat-msg-meta`, `.chat-msg-body` | Dòng tin; tin của mình nền `--accent-soft`, plaintext giữ ngắt dòng (`pre-wrap`). |
| Soạn | `.chat-compose`, `.chat-attach` | Form soạn + tệp đính kèm từ kho; HTMX nối dòng trả về. |
| Realtime | `.typing-bar`, `.enc-pending` | "Ai đang gõ…" ẩn khi JS tắt (`x-cloak`); dòng mã hoá hiện placeholder tới khi client giải mã. |

## G16 — Dashboard & báo cáo (12/2026)

| Thành phần | Class / bảng | Ghi chú |
|---|---|---|
| Trang dashboard | `.zb-dash`, `.zb-grid` | Server-render; JS tắt vẫn xem được số liệu. |
| Widget | `.zb-widget`, `.zb-chart` | SVG vẽ tay phía server — không thư viện chart ngoài. |
| Số lớn (stat) | `.zb-stat-num` | count / sum / avg / min / max trên bộ lọc G4. |
| E2EE chờ khoá | `.zb-e2ee-note` | Bảng riêng tư: server chỉ thấy ciphertext; client mở khoá rồi tự tổng hợp (dashboard.js). |
| Bảng lớn | `dash_aggregates`, `dash_table_stats` | Ngưỡng 50k dòng: worker tính sẵn mỗi 30s; mở trang chỉ đọc kết quả kèm mốc `computed_at`. |
| Báo cáo email | `dash_reports` + worker `report_loop` | Daily/weekly/monthly theo giờ UTC; thư kèm PNG dashboard tại thời điểm gửi. SMTP relay plaintext (tài liệu nêu giới hạn). |
| Xuất file | `dash_snapshots` | PNG vẽ tay bằng image crate; PDF 1 trang nhúng đúng canvas đó. |

Quy tắc thêm cho G16: widget không tự phát minh cú pháp lọc — mọi bộ lọc đi qua `data::filter_where` của dạng xem G4; base E2EE không bao giờ tổng hợp ở server.

Quy tắc thêm cho G14: dòng tin mã hoá giữ placeholder `.enc-pending` chứ không để trống — người không mở được khoá vẫn biết tin tồn tại.
