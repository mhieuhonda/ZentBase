# Hệ plugin (G19)

ZentBase mở rộng được mà **không mở cửa cho mã lạ**: giao diện chỉ nhận khai
báo màu / logo / bo góc qua cấu hình, backend chỉ chạy binary / script mà chủ
hệ thống đặt sẵn trên máy chủ. Không marketplace, không tải động từ mạng —
chủ hệ thống khai báo, hệ thống tuân theo.

## Viết plugin đầu tiên

**Tầng giao diện** (chỉ cần `.env`, không viết code): đặt `ZB_UI_ACCENT`
màu nhấn là đủ — server tự suy màu đậm / nhạt cho cả chủ đề sáng và tối;
tuỳ chọn `ZB_UI_NAME` đổi tên hiển thị, `ZB_UI_LOGO` trỏ tệp logo trên máy
chủ (tối đa 1 MB), `ZB_UI_RADIUS` bo góc. Khởi động lại; xem kết quả ở
trang **Plugin** (`/app/plugins`). CSP giữ nguyên đúng từng chữ — theme sinh
ra từ hex đã kiểm tra, không có đường chèn CSS từ ngoài.

**Tầng backend** (một script có sẵn trên máy chủ): viết script gì cũng được
miễn thoát 0 khi xong. Ví dụ script theo dõi số bản ghi:

```bash
#!/usr/bin/env bash
# /usr/local/bin/dem-so-ban-ghi.sh — đếm bản ghi qua REST rồi in ra stdout.
curl -sS -H "Authorization: Bearer $ZENTBASE_TOKEN" \
     "$ZENTBASE_URL/api/v1/bases" | head -c 400
echo
```

Biến môi trường worker đưa cho mỗi lần chạy: `ZENTBASE_URL` (URL gốc),
`ZENTBASE_TOKEN` (token API riêng của plugin, xoay mỗi lần khởi động),
`ZENTBASE_PLUGIN` (tên plugin). Token có phạm vi theo khai báo `write`.
Khai báo trong tệp JSON trỏ bởi `ZB_PLUGINS_FILE` (xem dưới), cấp quyền cho
vai `plugin:<tên>` ở trang Plugin, xem nhật ký từng lần chạy ở đó.

## Hai tầng tách bạch

- **Plugin giao diện**: một nhóm biến `ZB_UI_*` trong `.env`. Màu sinh ra tệp
  CSS **cùng nguồn** `/brand/theme.css`, logo phục vụ tại `/brand/logo`
  (cùng nguồn). CSP giữ nguyên đúng từng chữ như trước G19 — `script-src 'self'`
  không đổi, không nạp một dòng JavaScript ngoài nào.
- **Plugin backend**: mỗi entry trong tệp JSON trỏ tới binary / script có sẵn
  trên đĩa, chạy trong **worker nền sẵn có** theo chu kỳ. Chậm hay treo thì
  worker chịu — trang web không nằm trên đường chạy bao giờ.

## Plugin giao diện

Khai báo trong `.env` rồi khởi động lại; xem kết quả tại trang **Plugin**
(`/app/plugins`, cần quyền `plugin.manage`). Các biến:

| Biến | Ý nghĩa |
| --- | --- |
| `ZB_UI_ACCENT` | Màu nhấn, `#rgb` hoặc `#rrggbb`. Chỉ cần biến này là đủ — server tự suy ra màu đậm / nhạt cho cả chủ đề sáng lẫn tối |
| `ZB_UI_ACCENT_STRONG` / `ZB_UI_ACCENT_SOFT` | Ghi đè đậm / nhạt nếu không muốn dùng bản tự suy |
| `ZB_UI_BG`, `ZB_UI_SURFACE`, `ZB_UI_INK`, `ZB_UI_MUTED`, `ZB_UI_LINE`, `ZB_UI_DANGER` | Màu nền / chữ của **chủ đề sáng**; chủ đề tối giữ bảng màu sẵn |
| `ZB_UI_RADIUS` | Bo góc toàn cục, 0–24 px |
| `ZB_UI_NAME` | Tên hiển thị thay wordmark "ZentBase" (tiêu đề trang, thanh trên) |
| `ZB_UI_LOGO` | Đường dẫn tệp logo trên máy chủ: `.svg` `.png` `.jpg` `.webp` `.gif`, tối đa 1 MB |

Giá trị màu sai định dạng bị chặn ngay khi khởi động — tệp theme sinh ra chỉ
chứa hex đã kiểm tra, không có đường chèn CSS từ ngoài.

## Plugin backend

Khai báo bằng tệp JSON trỏ bởi `ZB_PLUGINS_FILE` (bỏ trống = không plugin nào):

```json
[
  {
    "name": "sync-kho",
    "command": "/usr/local/bin/sync-kho.sh",
    "args": ["--dem"],
    "interval_secs": 300,
    "timeout_secs": 120,
    "write": false
  }
]
```

- `name`: 2–28 ký tự thường, số, gạch ngang — dùng làm khoá mọi nơi.
- `command`: **đường dẫn tuyệt đối** tới binary / script có sẵn trên máy chủ.
  Không tải động từ mạng, không shell middleman — lệnh sai tệp là lỗi khi chạy.
- `interval_secs`: chu kỳ chạy (30–86400), `timeout_secs`: trần một lần chạy
  (5–3600), `write`: token của plugin có phạm vi ghi hay chỉ đọc.
- Tệp hỏng, tên trùng nhau, tên đụng username người thật → **khởi động bị chặn**
  kèm thông báo rõ — sai cấu hình không bao giờ chạy nửa vờ.

### Tài khoản, quyền, nhật ký

Mỗi lần khởi động, hệ thống dựng cho từng plugin:

- một **tài khoản API riêng** `plugin-<tên>` — ẩn khỏi mọi danh sách người
  dùng, không đăng nhập được (mật khẩu là giá trị ngẫu nhiên không ai giữ);
- một **vai riêng** `plugin:<tên>` — ban đầu **không có quyền gì**; chủ hệ
  thống cấp đúng việc plugin làm qua trang Plugin hoặc REST (xem dưới);
- một **token API xoay mỗi lần khởi động** — plaintext chỉ tồn tại trong bộ
  nhớ tiến trình để nhúng vào môi trường plugin, DB chỉ lưu SHA-256.

Mỗi lần chạy ghi một hàng `plugin_runs` (trạng thái, exit code, stdout/stderr
cắt 8 000 ký tự, thời lượng) và một **audit entry riêng** `plugin.run` với actor
là đúng tài khoản plugin đó.

### Hợp đồng chạy

Worker spawn lệnh với các biến môi trường:

| Biến | Giá trị |
| --- | --- |
| `ZENTBASE_URL` | URL gốc máy chủ (`ZB_PUBLIC_URL`) |
| `ZENTBASE_TOKEN` | Token API của plugin — dùng `Authorization: Bearer` khi gọi lại REST `/api/v1` |
| `ZENTBASE_PLUGIN` | Tên plugin đang chạy |

Quy ước: thoát 0 = xong; khác 0 = thất bại (ghi nhật ký, chu kỳ sau tự chạy
lại — không retry riêng); chạy quá `timeout_secs` thì worker **kết thúc tiến
trình** và ghi `timeout`. Nhiều plugin chạy song song từng task riêng — một
plugin treo không giữ plugin khác và không đụng trang web.

## E2EE nằm ngoài tầm với

Nội dung mã hoá đầu-cuối chỉ truy cập được qua **phiên trình duyệt**. Mọi API
token — kể cả token của plugin được cấp đủ mọi quyền — đều bị từ chối ở:
toàn bộ `/api/v1/e2ee/*` (thiết bị, khoá, DEK bọc, bản sao lưu, tệp riêng tư),
tải tệp thuộc không gian E2EE, và danh sách thiết bị khoá của phòng chat mật.
Mỗi lần chặn đều ghi audit `e2ee.token_denied`. Plugin không có khoá, không
đọc được bản rõ, và cũng không lấy được ciphertext.

## REST

| Endpoint | Chức năng |
| --- | --- |
| `GET /api/v1/plugins` | Danh sách plugin + lần chạy cuối |
| `PATCH /api/v1/plugins/{name}` | Bật/tắt (`is_active`) hoặc cấp lại `permissions` |
| `GET /api/v1/plugins/{name}/runs` | Nhật ký 20 lần chạy gần nhất |
| `POST /api/v1/plugins/{name}/run` | Hẹn chạy ngay — worker nhận trong ~5 giây |

Tất cả cần quyền `plugin.manage` (owner / admin). Trang web `/app/plugins`
dùng đúng các API nội bộ này.

## Giới hạn hiện tại

- Không marketplace, không nạp động: đổi danh sách plugin là sửa tệp JSON rồi
  khởi động lại — chủ ý của thiết kế, không phải thiếu sót.
- Plugin giao diện là biến môi trường nên đổi chủ đề phải restart (nhanh, và
  theme.css được cache theo ETag).
- stdout / stderr buffer trong bộ nhớ worker trước khi cắt — plugin in hàng
  chục MB mỗi lần chạy là lạm dụng tài nguyên, hãy tự giới hạn.
- Token của E2EE-base bảng dữ liệu (cell đã mã hoá) vẫn đọc được qua API bản
  ghi như những chuỗi mù — bản rõ không bao giờ tồn tại phía máy chủ.

## Kiểm tra

`scripts/smoke_g19.sh` (hoặc `./scripts/smoke_2_0.sh` chạy cả bảy giai đoạn)
dựng một server thật trên database riêng với plugin giao diện + ba plugin
backend (gọi API thật, treo quá trần, chạy thật), kiểm đủ: chủ đề màu +
logo + CSP giữ nguyên từng chữ; plugin treo không làm chậm trang; token
plugin gọi được API đúng quyền, bị chặn ở E2EE; audit entry và nhật ký
chạy đủ; tắt plugin thì không chạy lại.
