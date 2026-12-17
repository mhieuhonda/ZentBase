# Federation — Chia sẻ liên máy chủ (G18)

## Dựng federation đầu tiên (hai máy chủ đã khai báo lẫn nhau)

1. Mỗi máy chủ đặt `ZB_SERVER_NAME` (tên hiển thị) và `ZB_PUBLIC_URL` (URL
   gốc như bên kia nhìn thấy) trong `.env`, khởi động lại. Khoá Ed25519 sinh
   lần đầu chạy và lưu trong DB — kiểm tra `/.well-known/zentbase` trả
   tên, instance id, phiên bản và khoá công khai.
2. Bên A vào **Liên máy chủ** (`/app/federation`) khai báo URL bên B (tải
   well-known, ghim khoá + phiên bản). Bên B làm ngược lại với URL bên A —
   hai máy chủ phải khai báo **lẫn nhau**; không tự kết nối máy chủ lạ.
3. Bấm "Thử" mỗi bên: 200 = hai chiều đã chạy; 403 = một chiều (bên kia
   chưa khai báo bạn).
4. Tạo share bên phát sinh: chọn bảng hoặc tệp, chọn peer — luôn **chỉ
   đọc**. Nhận **mã mời** hiển thị tại `/fed/invite/<code>` (sống 7 ngày;
   cùng share sinh lại đúng một mã).
5. Bên nhận dán mã vào trang Liên máy chủ của máy mình — mirror bảng là
   base + bảng cục bộ bình thường, worker kéo delta mỗi 20 giây; mirror
   tệp là tệp cục bộ khoá chỉ đọc. Thu hồi bên phát sinh có hiệu lực bên
   nhận trong ~1 phút.

Lưu ý: **major version phải khớp** — khác major bị từ chối kèm thông báo
rõ; share đang chạy mà bên gốc nâng major bị treo (`suspended`) chờ quản trị
xử lý. **Nội dung E2EE không federate** — bị từ chối ngay khi tạo share.

## Mô hình tin cậy

Hai ZentBase chia sẻ tệp / bảng cho nhau **không qua dịch vụ trung gian nào** — không relay, không SaaS. Định danh của mỗi máy chủ là **một cặp khoá Ed25519** sinh lần đầu dùng và lưu trong bảng `fed_node_key` (một hàng duy nhất, như secret webhook của G8).

- `/.well-known/zentbase` công khai tên hiển thị, định danh nút (`instance_id`), phiên bản và khoá công khai (base64). Không có gì bí mật ở đây — khoá này để bên kia **ghim**.
- Chỉ hoạt động giữa các máy chủ **đã khai báo lẫn nhau** trong cấu hình (bảng `fed_peers`). Khi khai báo, ZentBase tải well-known của bên kia và ghim khoá công khai + phiên bản; khoá ghim một lần — nếu bên kia quay khoá, mọi chữ ký không khớp và phải xoá khai báo cũ rồi khai báo lại (fail closed).
- Mọi yêu cầu liên máy chủ phải kèm chữ ký Ed25519 trên `(định danh, dấu thời gian, phương thức, đường dẫn, SHA-256 body)`; dấu thời gian lệch quá ±5 phút bị coi là replay và từ chối. Peer chưa khai báo, khoá sai, dấu thời gian cũ — tất cả trả 401, không chìa thêm chi tiết.
- Nút "Thử" trên trang Liên máy chủ gọi `/fed/v1/ping` có chữ ký: 200 = hai chiều (bên kia đã khai báo bạn), 403 = một chiều (bên kia chưa khai báo bạn), lỗi nối = không tới được.

## Luồng chia sẻ bảng / tệp

1. Quản trị bên phát sinh tạo share (chọn bảng hoặc tệp, chọn peer) — chế độ luôn là **chỉ đọc**.
2. Hệ thống ký payload mời bằng khoá riêng của máy chủ phát sinh và trả **mã mời** `<base64 payload>.<base64 chữ ký>`, hiển thị cả tại `/fed/invite/<code>` (công khai, chỉ mô tả + xuất lại mã). Mã mời sống 7 ngày; cùng một share luôn sinh lại đúng một mã (Ed25519 deterministic).
3. Quản trị bên nhận dán mã vào trang Liên máy chủ của máy chủ mình. Bên nhận kiểm tra **theo đúng thứ tự**: peer phát sinh đã khai báo chưa → chữ ký có khớp khoá đã ghim không → mã có dành cho máy chủ mình không → còn hạn không → **major version có khớp không** → nội dung có phải E2EE không. Chỉ qua hết mới dựng mirror.
4. Mirror bảng là một base + bảng cục bộ bình thường, cấu trúc clone theo gốc; tồn tại của hàng `fed_inbound_shares` là dấu **chỉ đọc**: mọi đường ghi (tạo / sửa / xoá bản ghi, đổi cấu trúc, xoá bảng, bật link chia sẻ công khai) đều bị chặn ở tầng dữ liệu với thông điệp rõ ràng. Mirror tệp là một tệp cục bộ (blob sao về kho của bên nhận) cũng bị khoá đổi tên / di chuyển / xoá / chia sẻ lại.
5. Worker đồng bộ mỗi 20 giây kéo delta bản ghi theo con trỏ `(modified_at, id)`; trash / restore bên gốc cũng lan (cả hai thao tác đều chạm `modified_at`). Thu hồi bên phát sinh có hiệu lực bên nhận trong **~1 phút** (đo thực tế 15–20 giây): mirror bị gỡ, quản trị nhận thông báo, audit hai đầu. Bên nhận tự gỡ thì báo ngược `/fed/v1/shares/{id}/unsubscribe` và share bên phát sinh chuyển `closed`.

## Phiên bản và E2EE

- **Major version phải khớp.** Khác major (ví dụ 0.x với 1.x) bị từ chối kèm thông báo rõ ngay khi nhận mời và ở mọi đầu `/fed/v1` (HTTP 409). Share đang chạy mà bên gốc nâng major bị treo (`suspended`), giữ mirror và báo quản trị xử lý — không âm thầm ngắt.
- **Nội dung riêng tư không federate.** Bảng trong base E2EE và tệp trong không gian E2EE bị từ chối ngay khi tạo share; endpoint bản ghi và tệp cũng tự phòng (kiểm lại cờ E2EE trước khi trả dữ liệu). Nguyên tắc 10 giữ nguyên: federation không bao giờ là lý do phải mở khoá.

## API

REST quản trị (`/api/v1/federation`, quyền `member.manage` — trang web gọi cùng tầng logic này):

| Endpoint | Chức năng |
| --- | --- |
| `GET/POST /api/v1/federation/peers` | danh sách / khai báo peer (ghim khoá) |
| `DELETE /api/v1/federation/peers/{id}` | xoá peer (gỡ kèm mirror đang nhận) |
| `POST /api/v1/federation/peers/{id}/ping` | bắt tay hai chiều |
| `GET/POST /api/v1/federation/shares` | danh sách (kèm mã mời) / tạo share |
| `POST /api/v1/federation/shares/{id}/revoke` | thu hồi |
| `GET/POST /api/v1/federation/inbound` | danh sách share nhận / chấp nhận mã mời |
| `DELETE /api/v1/federation/inbound/{id}` | gỡ share nhận (báo ngược unsubscribe) |

Wire API giữa hai máy chủ (`/fed/v1`, xác thực bằng chữ ký Ed25519 của peer): `ping`, `shares/{id}/accept`, `shares/{id}/status`, `shares/{id}/schema`, `shares/{id}/records` (delta theo `since` + `after_id`), `shares/{id}/file`, `shares/{id}/unsubscribe`.

## Cấu hình

```bash
ZB_SERVER_NAME=ZentBase của tôi       # tên hiển thị trong well-known + lời mời
ZB_PUBLIC_URL=https://zentbase.example   # URL gốc máy chủ này như bên kia nhìn thấy
```

Máy chủ tự chạy plain HTTP phía sau reverse proxy HTTPS như thường lệ — `ZB_PUBLIC_URL` chỉ là URL công bố trong mã mời. Lưu ý: bản build hiện tại không bật TLS client cho reqwest (như webhook G8), peer khai báo qua http nội bộ hoặc URL đã proxy.

## Giới hạn hiện tại

- Chia sẻ federation luôn **chỉ đọc** (như tiêu chí G18); bản ghi không ghi ngược về máy chủ gốc.
- Attachment và link-to-record trong bảng mirror hiển thị giá trị thô — id tệp / bản ghi gốc không tồn tại cục bộ.
- Đồng bộ một chiều kéo (poll 20 giây); không có push realtime giữa hai máy chủ.

## Kiểm tra

`scripts/smoke_g18.sh` (hoặc `./scripts/smoke_2_0.sh` chạy cả bảy giai đoạn)
dựng hai server thật trên hai database riêng, chạy đủ: khai báo hai chiều,
bắt tay, chia sẻ bảng chỉ đọc, chặn mọi đường ghi trên mirror, delta sửa /
thêm / thùng rác / khôi phục, thu hồi trong ~1 phút, audit hai đầu, chia sẻ
hai chiều, chia sẻ tệp, từ chối khác major, từ chối E2EE, từ chối mã mời
giả mạo.
