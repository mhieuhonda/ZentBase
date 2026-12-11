# ZentBase — Lộ trình sản phẩm

ZentBase là một nền tảng tự host hợp nhất hai loại nhu cầu mà ngày nay thường phải chạy hai hệ thống riêng: **quản lý tệp và chia sẻ** (hướng Nextcloud) và **quản lý dữ liệu có cấu trúc** (hướng NocoDB). Toàn bộ được viết lại bằng Rust từ con số không, không mang theo mã nguồn của hai dự án gốc, chỉ mang lại những gì chúng làm tốt nhất.

Tài liệu này mô tả trình tự phát triển đầy đủ và tiêu chí nghiệm thu của từng giai đoạn, **không gắn với mốc thời gian cụ thể**. Một giai đoạn chỉ được coi là hoàn tất khi mọi tiêu chí nghiệm thu của nó đều đạt; giai đoạn sau chỉ mở khi giai đoạn trước đã đóng.

## 1. Tầm nhìn

- **Một nơi cho cả tệp và dữ liệu.** Người dùng upload tài liệu, chia sẻ cho đồng nghiệp, đồng thời quản lý các bảng dữ liệu (kho, dự án, nhân sự, thống kê…) ngay trên cùng giao diện; bản ghi dữ liệu và tệp đính kèm liên kết chặt với nhau thay vì sống ở hai thế giới riêng.
- **Đơn giản khi vận hành.** Một binary Rust, một PostgreSQL, một thư mục tệp (hoặc kho S3-compatible). Không cần dàn dựng hàng chục container để có một hệ thống dùng được.
- **Nhanh và nhẹ.** Giao diện render phía server (Askama + HTMX), không framework SPA; thao tác phản hồi cục bộ, tải nhẹ, dùng tốt trên mạng di động và máy tính cấu hình thấp.
- **Bảo mật mặc định.** Đăng nhập bằng tên người dùng / email và mật khẩu; mật khẩu được băm Argon2id, không bao giờ lưu hoặc ghi log dạng thô; phiên đăng nhập được quản lý chặt trong cơ sở dữ liệu.
- **Phân quyền xuyên suốt.** Mọi tài nguyên — base, bảng, dạng xem, tệp, thư mục — nằm trong một mô hình quyền thống nhất, được kiểm tra tập trung ở một tầng duy nhất của mã nguồn.

## 2. Phạm vi của bản 1.0

### Làm (in scope)

- Quản lý tệp: upload kể cả tệp lớn (chia khối), cây thư mục, chia sẻ bằng đường link, thùng rác, phiên bản, xem trước (preview).
- Quản lý dữ liệu: base, bảng, khoảng 20 kiểu trường, dạng xem grid / kanban / gallery / calendar / form, bộ lọc – sắp xếp – nhóm.
- Liên kết hai thế giới: trường attachment trong bảng dùng chung hạ tầng tệp; bình luận và dòng thời gian hoạt động cho cả bản ghi và tệp.
- Đăng ký / đăng nhập bằng tên người dùng, email và mật khẩu (Argon2id), phân quyền RBAC hai tầng (toàn cục + theo tài nguyên), nhật ký kiểm tra (audit log).
- REST API đầy đủ kèm API token, webhook, nhập CSV / XLSX / JSON, xuất CSV / XLSX.
- Ứng dụng kèm theo: Notes, Calendar, Photos — phát triển sau phần lõi nhưng nằm trong 1.0.
- Giao diện tiếng Việt và tiếng Anh, dark mode, tối ưu cho cả điện thoại và máy tính.

### Không làm trong 1.0 (out of scope)

- Client đồng bộ desktop kiểu Nextcloud Desktop.
- Mã hoá đầu-cuối-cuối (E2EE) cho nội dung người dùng.
- Chia sẻ liên máy chủ (federation).
- Bộ soạn thảo văn bản cộng tác thời gian thực (office suite).
- Native mobile app.
- Hệ thống marketplace / plugin của bên thứ ba.

Các mục trên nằm trong định hướng sau 1.0 (mục 7) — cân nhắc làm sau khi 1.0 phát hành, không cam kết trong 1.0.

## 3. Nguyên tắc kỹ thuật

1. PostgreSQL là nguồn sự thật duy nhất cho mọi metadata (người dùng, quyền, base, bảng, dạng xem, chỉ mục tệp). Nội dung nhị phân của tệp nằm ở storage layer phía sau một trait thống nhất.
2. Server-rendered + HTMX. JavaScript chỉ tăng cường tương tác; không có framework frontend; mọi trang vẫn dùng được ở mức cơ bản khi JS bị tắt.
3. API-first: mỗi tính năng được làm API trước, giao diện chỉ là một client gọi đúng API nội bộ đó — không có tính năng nào chỉ tồn tại trong UI.
4. Mọi thao tác ghi đều đi qua tầng kiểm tra quyền tập trung; không handler nào tự kiểm tra quyền rời rạc theo kiểu riêng.
5. Migration SQLx theo phiên bản, chạy tự động khi binary khởi động; không bao giờ sửa schema bằng tay ngoài migration.
6. Công việc dài (import, thumbnail, trích xuất nội dung, export) chạy trên worker nền, hàng đợi dựng trên bảng `jobs` trong PostgreSQL với SKIP LOCKED.
7. Realtime dùng SSE (Server-Sent Events); chỉ cân nhắc WebSocket khi xuất hiện nhu cầu hai chiều thực sự.
8. Sau mỗi giai đoạn, main phải là nhánh chạy được; không giữ nhánh "nửa vời" tồn tại lâu.
9. Mọi lỗi phân quyền đều ghi audit log, kể cả khi bị từ chối.

## 4. Kiến trúc đích (tóm tắt)

- **Axum** làm HTTP layer, **Askama** render HTML, **HTMX** xử lý tương tác cục bộ, **Alpine.js** cho vài tương tác UI nhỏ phía client (menu, popup, toggle).
- **SQLx** truy cập PostgreSQL với migration versioned; truy vấn runtime ưu tiên prepared statement, truy vấn compile-time dùng ở những chỗ cần an toàn tuyệt đối.
- Storage: trait `FileStore` với hai hiện thực — `LocalStore` (mặc định, thư mục trên đĩa) và `S3Store` (tuỳ chọn, API S3-compatible).
- Worker nền: cùng binary, có thể chạy chung hoặc tách process; hàng đợi dựa trên PostgreSQL.
- Quan sát: tracing có cấu trúc ra stdout, endpoint metrics Prometheus, healthcheck nông (process sống) và sâu (DB + storage còn hoạt động).

## 5. Các giai đoạn phát triển

> Quy ước: mỗi giai đoạn gồm **Mục tiêu**, **Công việc chính**, **Tiêu chí nghiệm thu**. Không gắn mốc thời gian.

### G0 — Nền móng kỹ thuật

**Mục tiêu:** dựng khung chạy được của hệ thống, chuẩn hoá cách viết code, cách triển khai và kiểm tra tự động cho toàn bộ các giai đoạn sau.

**Công việc chính:**

- Khung Axum: router, trạng thái ứng dụng, tầng lỗi thống nhất, trang lỗi (404 / 500), healthcheck phản ánh trạng thái DB.
- Cấu hình qua biến môi trường (hỗ trợ `.env`), tài liệu hoá từng biến trong `.env.example`.
- Logging / tracing có cấu trúc; request log qua tower-http.
- Đường ống Askama + HTMX + design system CSS tự viết (không dùng UI framework); bố cục shell ứng dụng dùng chung cho các trang sau này.
- Migration SQLx đầu tiên: `users`, `sessions`, `roles`, `permissions`, `role_permissions`, `user_roles`, `audit_log`.
- Docker multi-stage lên nền Alpine 3.17.4, docker-compose kèm PostgreSQL 18.6, CI kiểm tra fmt / build / test trên mọi push.

**Tiêu chí nghiệm thu:**

- [x] `docker compose up` dựng toàn hệ thống từ máy trắng, không cần bước thủ công nào.
- [x] CI xanh trên main; fmt và build là bắt buộc.
- [x] `/health` phản ánh đúng trạng thái kết nối PostgreSQL.
- [x] Design system có bộ token (màu, khoảng cách, chữ) và ít nhất các thành phần: nút, ô nhập, thẻ, biểu mẫu — dùng lại được ở mọi màn hình sau.

### G1 — Đăng nhập / đăng ký bằng biểu mẫu & quản lý phiên

**Mục tiêu:** cổng vào duy nhất của hệ thống là biểu mẫu tên người dùng / email + mật khẩu, hoạt động an toàn ngay từ ngày đầu.

**Công việc chính:**

- Đăng ký tài khoản: tên người dùng (duy nhất, không phân biệt hoa thường), email (duy nhất), mật khẩu; mật khẩu băm bằng Argon2id; chính sách mật khẩu theo chiều dài, chặn danh sách mật khẩu phổ biến.
- Đăng nhập bằng tên người dùng hoặc email + mật khẩu; thông báo lỗi không phân biệt sai tài khoản hay sai mật khẩu để tránh dò tài khoản, thời gian phản hồi được cân bằng khi tài khoản không tồn tại.
- Quản lý phiên: session lưu DB, cookie `HttpOnly` / `SameSite=Lax` / `Secure` (bật khi chạy HTTPS), gia hạn trượt theo hoạt động, phiên hết hạn được dọn dẹp.
- Người dùng đầu tiên của hệ thống tự trở thành chủ sở hữu (bootstrap admin); những người sau vào theo vai mặc định cấu hình được.
- Trang tài khoản cá nhân: thông tin cơ bản, danh sách phiên đang hoạt động (thiết bị, thời gian), đăng xuất thiết bị hiện tại và "đăng xuất mọi thiết bị".
- Đổi mật khẩu: yêu cầu mật khẩu hiện tại, thu hồi toàn bộ phiên khác sau khi đổi.
- Chặn dò quấy rối: giới hạn tỷ lệ theo IP trên cả đăng nhập và đăng ký.
- Audit log cho toàn bộ luồng xác thực: đăng ký, đăng nhập thành công / thất bại, đăng xuất, đổi mật khẩu, phiên bị thu hồi.

**Tiêu chí nghiệm thu:**

- [x] Đăng ký → đăng nhập → đăng xuất chạy được trên môi trường thật; người dùng đầu tiên nhận vai owner.
- [x] Mật khẩu chỉ tồn tại dưới dạng băm Argon2id; mật khẩu yếu hoặc phổ biến bị từ chối với thông báo rõ.
- [x] Phiên bị thu hồi đúng khi đăng xuất mọi thiết bị và sau khi đổi mật khẩu.
- [x] Rate limit chặn được dò mật khẩu máy móc; audit log ghi đủ luồng xác thực.

### G2 — Hệ phân quyền đầy đủ

**Mục tiêu:** một mô hình quyền thống nhất cho toàn hệ thống, đủ mạnh cho nhóm nhỏ và đủ chặt cho tổ chức.

**Công việc chính:**

- RBAC hai tầng: vai toàn cục (owner / admin / member / viewer) và vai theo tài nguyên (giới hạn trong một base hoặc một thư mục).
- Permission keys chi tiết (ví dụ `base.create`, `record.edit`, `file.upload`, `share.create`, `member.invite`), gán cho vai qua bảng `role_permissions`; hỗ trợ vai tuỳ chỉnh.
- Tầng kiểm tra quyền tập trung dạng extractor / middleware của Axum; thao tác nào không có quyền thì UI không hiển thị nút và API vẫn chặn khi bị gọi trực tiếp.
- Trang quản trị thành viên: mời qua đường dẫn an toàn (hết hạn, một lần dùng), đổi vai, vô hiệu hoá thành viên.
- Audit log có giao diện xem: ai, làm gì, với đối tượng nào, khi nào, từ đâu — lọc theo người dùng và loại hành động.
- Nhãn hiệu "vai hiện tại" hiển thị ở mọi nơi phân quyền chênh nhau để người dùng hiểu vì sao bị chặn.

**Tiêu chí nghiệm thu:**

- [x] Mọi endpoint ghi đều bị chặn đúng khi thiếu quyền, kể cả gọi trực tiếp không qua UI.
- [x] Mời thành viên bằng link dùng được và hết hạn đúng cấu hình.
- [x] Audit log ghi đủ thao tác ghi và các lần từ chối quyền; chỉ admin mới xem được.

### G3 — Lõi dữ liệu (base / bảng / trường / bản ghi)

**Mục tiêu:** phần cốt lõi của NocoDB: dựng được base, bảng, trường và bản ghi với đầy đủ kiểu trường thông dụng, chạy mượt qua API.

**Công việc chính:**

- Mô hình: base → table → field / record; khái niệm trường chính (primary field) dùng làm nhãn bản ghi.
- Kiểu trường: single line, long text, number, decimal, currency, percent, date, datetime, duration, checkbox, single select, multi select, user, attachment, link-to-record, formula, lookup, rollup, auto-number, created time, modified time, created by, modified by.
- Validation theo kiểu trường, giá trị mặc định, ràng buộc không rỗng, giới hạn lựa chọn.
- API CRUD bản ghi (đơn và batch), phân trang theo cursor, sắp xếp ổn định (stable sort) với khóa phụ là id.
- Soft delete bản ghi, thùng rác bảng, khôi phục; siêu dữ liệu bảng (thứ tự cột, độ rộng) lưu theo người dùng.
- Chiến lược lưu: dữ liệu thường nằm ở cột riêng trong bảng vật lý; trường động ít chọn lọc (select) nằm ở JSONB có chỉ mục GIN; link-to-record dùng bảng nối.

**Tiêu chí nghiệm thu:**

- [x] Tạo base / bảng / 22 kiểu trường, nhập – sửa – xoá bản ghi qua API; sai kiểu dữ liệu bị từ chối với thông báo rõ.
- [x] Formula / lookup / rollup tính đúng trên bộ test cố định.
- [x] Thêm 100 nghìn bản ghi vào một bảng, các truy vấn danh sách có phân trang cursor vẫn trả lời dưới 150 ms (bản địa, bộ dữ liệu chuẩn).

### G4 — Dạng xem dữ liệu

**Mục tiêu:** cùng một bảng dữ liệu nhìn được theo nhiều kiểu, cấu hình được và chia sẻ được.

**Công việc chính:**

- Grid view: render phía server, sửa ô trực tiếp qua HTMX, mở rộng bản ghi thành panel chi tiết; phân trang / cuộn vô hạn theo khối.
- Bộ lọc – sắp xếp – nhóm dạng chồng (stack), lưu theo dạng xem; trường ẩn/hiện, độ rộng cột, chiều cao hàng theo người dùng.
- Kanban (nhóm theo single select / user), gallery (hiện trường attachment), calendar (nhóm theo date / datetime), form view (nhập nhanh + form công khai có chống spam cơ bản).
- Chia sẻ dạng xem bằng link chỉ đọc (tắt được bất cứ lúc nào), khóa dạng xem để chỉ admin sửa cấu hình.
- Xuất nhanh dạng xem hiện tại ra CSV.

**Tiêu chí nghiệm thu:**

- [x] Tạo và cấu hình được cả 5 kiểu dạng xem; bộ lọc / nhóm áp dụng đúng trên dữ liệu thật.
- [x] Sửa ô trong grid không cần tải lại trang; thao tác lỗi có thông báo và không làm hỏng dữ liệu.
- [x] Link chia sẻ chỉ đọc hoạt động và bị chặn đúng khi tắt.

### G5 — Tệp & chia sẻ

**Mục tiêu:** phần cốt lõi của Nextcloud: lưu trữ, tổ chức và chia sẻ tệp một cách tin cậy.

**Công việc chính:**

- Upload đơn và upload chia khối tiếp tục được (resumable) cho tệp lớn; kiểm tra tổng dung lượng theo quota người dùng.
- Storage trait `FileStore` với `LocalStore` và `S3Store`; checksum khớp sau khi ghi.
- Cây thư mục với thao tác đổi tên, di chuyển, sao chép; tên tệp chuẩn hoá an toàn đa ngôn ngữ.
- Chia sẻ bằng link: hết hạn theo ngày, mật khẩu tuỳ chọn, chỉ tải xuống, thu hồi tức thì.
- Thùng rác với khôi phục; phiên bản tệp (giữ N bản gần nhất theo cấu hình).
- Preview: thumbnail ảnh, xem trước PDF và văn bản phổ biến; pipeline tạo thumbnail chạy trên worker nền.
- Tìm kiếm theo tên tệp (instant) và nội dung phổ biến (PDF / văn phòng) qua trích xuất worker và chỉ mục FTS của PostgreSQL.

**Tiêu chí nghiệm thu:**

- [x] Upload tệp 1 GB qua mạng chậm vẫn hoàn tất nhờ chia khối; checksum khớp.
- [x] Chia sẻ link với hết hạn + mật khẩu hoạt động đúng cả trường hợp từ chối.
- [x] Xoá → thùng rác → khôi phục giữ nguyên phiên bản và quyền.
- [x] Quota đầy khiến upload bị từ chối với thông báo rõ ràng, không ghi rác.

### G6 — Liên kết dữ liệu ↔ tệp

**Mục tiêu:** điểm khác biệt của ZentBase: tệp và bản ghi là một thể thống nhất, không phải hai hệ thống kề nhau.

**Công việc chính:**

- Trường attachment trong bảng ghi tệp vào đúng `FileStore` dùng chung, tái dùng toàn bộ chia sẻ / preview / quota của G5.
- Chọn tệp cho attachment từ chính kho tệp đã có (không cần upload lại).
- Bình luận trên bản ghi và trên tệp, có đề cập (@mention) và đếm chưa đọc.
- Dòng thời gian hoạt động cho bản ghi và tệp: ai sửa gì, khi nào.
- Gallery view đọc trực tiếp attachment của bảng như một thư viện ảnh.

**Tiêu chí nghiệm thu:**

- [x] Gắn tệp từ kho vào bản ghi và mở preview không upload lại.
- [x] Bình luận + mention đẩy đúng thông báo cho người được nhắc.
- [x] Dòng thời gian ghi đủ các thay đổi của bản ghi trong session làm việc.

### G7 — Cộng tác thời gian thực

**Mục tiêu:** nhiều người cùng mở một bảng / thư mục không giẫm chân nhau.

**Công việc chính:**

- SSE channel theo dạng xem; thay đổi của bản ghi được đẩy tới những người đang mở cùng view.
- Presence: hiển thị ai đang xem cùng view; khóa bản ghi đang có người sửa (mềm: cảnh báo, không cản cứng).
- Xử lý xung đột: last-write-wins cho ô đơn lẻ, cảnh báo khi bản ghi đã đổi từ lúc người khác mở panel.
- Đồng bộ cấu trúc: thêm / đổi tên cột đẩy ngay cho người đang mở bảng.

**Tiêu chí nghiệm thu:**

- [x] Hai trình duyệt mở cùng grid, sửa ở một phía hiển thị ở phía kia trong khoảng một giây.
- [x] Presence hiển thị đúng số người và tự rời khi đóng tab.
- [x] Kết nối đứt rồi nối lại không làm lệch dữ liệu.

### G8 — API & tự động hoá

**Mục tiêu:** mọi thứ làm được trên UI đều làm được qua API, để hệ thống khác nối vào được.

**Công việc chính:**

- REST `/api/v1` đầy đủ cho base / bảng / trường / dạng xem / bản ghi / tệp / thư mục / chia sẻ; đặc tả OpenAPI sinh từ code.
- API token cá nhân: đặt tên, phạm vi (scope) đọc / ghi, hết hạn, thu hồi; mọi token đều đi qua cùng tầng phân quyền.
- Webhook: sự kiện (record.created, record.updated, file.uploaded…) tới URL cấu hình, ký HMAC, retry theo lịch, tắt tạm khi lỗi kéo dài.
- Import CSV / XLSX / JSON: so khớp cột, nhận dạng kiểu, chạy trên worker, báo cáo lỗi từng dòng; import lớn không làm nghẽn hệ thống.
- Export: toàn bộ base ra CSV / XLSX và snapshot cấu trúc; xuất được cả kho tệp (manifest + thư mục).

**Tiêu chí nghiệm thu:**

- [x] Đặc tả OpenAPI khớp thực tế (kiểm thử đối chiếu tự động với các endpoint chính).
- [x] Webhook ký đúng và retry đúng lịch khi endpoint nhận nằm im.
- [x] Import 100 nghìn dòng có báo cáo lỗi từng dòng và hoàn tất trên worker không làm treo UI.

### G9 — Ứng dụng kèm theo (Notes, Calendar, Photos)

**Mục tiêu:** những ứng dụng nhỏ mà hầu như nhóm nào cũng dùng, dựng trên nền đã có.

**Công việc chính:**

- Notes: ghi chú markdown, tìm kiếm, chia sẻ theo link, gắn tag; dữ liệu là bảng riêng trong cùng PostgreSQL.
- Calendar: sự kiện, lặp lại cơ bản, khách mời qua link, nhập / xuất iCal.
- Photos: thư viện tự động quét ảnh trong kho tệp, album, chia sẻ album chỉ đọc; dùng lại thumbnail pipeline.

**Tiêu chí nghiệm thu:**

- [x] Ba ứng dụng chạy được trên cả mobile và desktop với cùng hệ phân quyền và chia sẻ.
- [x] Calendar nhập đúng file iCal mẫu lớn (vài nghìn sự kiện) không mất sự kiện.
- [x] Photos quét tự động tệp ảnh mới upload trong vòng một phút (worker).

### G10 — Tìm kiếm & hiệu năng

**Mục tiêu:** hệ thống lớn lên vẫn nhanh; đo được chứ không cảm tính.

**Công việc chính:**

- Tìm kiếm toàn cục thống nhất (bản ghi, tệp, ghi chú, sự kiện) với phân quyền lọc kết quả trước khi trả về.
- Phân trang cursor cho mọi danh sách; cấm truy vấn OFFSET sâu.
- Cache: ETag cho tài nguyên tĩnh và preview, cache nhỏ trong process cho metadata nóng.
- Grid 10 nghìn dòng cuộn mượt (nạp theo khối HTMX); đo và in baseline p95 cho các thao tác chính vào tài liệu hiệu năng.

**Tiêu chí nghiệm thu:**

- [x] Kết quả tìm kiếm không lộ mục mà người dùng không có quyền xem.
- [x] Baseline p95 được đo lại mỗi bản phát hành lớn và ghi vào tài liệu.
- [x] Không có danh sách nào trong hệ thống còn dùng OFFSET sâu.

### G11 — Bảo mật & vận hành

**Mục tiêu:** yên tâm khi mở ra cho người thật dùng.

**Công việc chính:**

- Security headers + CSP chặt; CSRF cho mọi thao tác ghi của trình duyệt; rate limit phân tầng theo IP / người dùng.
- Kiểm toán phụ thuộc định kỳ (`cargo audit`) trong CI; phiên bản crate khóa trong `Cargo.lock`.
- Backup / restore: runbook với pg_dump + nội dung storage, có bài tập khôi phục chạy thật và ghi thời gian.
- Metrics Prometheus, log có cấu trúc, healthcheck sâu; tài liệu nâng cấp binary (dừng ngắn + migrate tự động).
- Chốt phiên làm việc: hết hạn không hoạt động, thu hồi khi tài khoản bị vô hiệu, danh sách thiết bị cho người dùng.

**Tiêu chí nghiệm thu:**

- [x] Backup → xoá sạch môi trường → restore được chứng minh từng bước trong tài liệu.
- [x] CI chạy cargo audit; cảnh báo nặng chặn merge.
- [x] CSP không có `unsafe-inline` cho script; mọi biểu mẫu có chống CSRF.

### G12 — Hoàn thiện & phát hành 1.0

**Mục tiêu:** biến tập tính năng thành sản phẩm phát hành được cho người ngoài.

**Công việc chính:**

- i18n tiếng Việt + tiếng Anh đầy đủ (không còn chuỗi cứng), dark mode hoàn thiện, rà soát UI trên danh sách máy thật (điện thoại cỡ nhỏ, tablet, desktop).
- Tài liệu tự host: cài đặt, cấu hình ban đầu, sao lưu / khôi phục, nâng cấp, xử lý sự cố.
- Công cụ chuyển dữ liệu: nhập base từ NocoDB cũ (metadata + dữ liệu), nhập tệp từ Nextcloud cũ (kèm cấu trúc thư mục và link chia sẻ chính).
- Ảnh multi-arch (amd64 / arm64), demo data generator để thử nhanh, trang so sánh ngắn cho người mới.

**Tiêu chí nghiệm thu (cùng là định nghĩa "bản chính thức và hoàn chỉnh"):**

- [ ] Mọi giai đoạn G1–G12 đều đóng với đủ tiêu chí nghiệm thu.
- [ ] Người lạ làm theo tài liệu dựng được hệ thống từ số không trong một buổi chiều mà không cần hỏi gì.
- [ ] Hai locale không còn chuỗi lệch; giao diện được rà trên cả điện thoại và máy tính cho mọi màn hình chính.
- [ ] Backup / restore kiểm chứng; cập nhật binary từ bản trước sang bản sau chạy trơn qua migration.
- [ ] Công cụ nhập từ NocoDB và Nextcloud chạy được với bộ dữ liệu mẫu thật.

## 6. Rủi ro chính và cách tiếp cận

- **Engine formula / lookup / rollup**: viết interpreter riêng an toàn (không eval tuỳ ý), bắt đầu với bộ hàm nhỏ, mở dần theo nhu cầu thật; mọi biểu thức chạy trong giới hạn thời gian và độ sâu.
- **Xung đột cộng tác thời gian thực**: chọn mô hình đơn giản trước (last-write-wins cho ô, khóa mềm cho bản ghi) thay vì CT phức tạp; chỉ nâng cấp khi dữ liệu thực tế đòi hỏi.
- **Preview đa định dạng**: mở chỉ từ từ — ảnh, PDF, văn bản trước; mỗi định dạng mới phải có bài test và giới hạn tài nguyên riêng để tránh lộ lỗ hổng xử lý file.
- **Import / export dữ liệu lớn**: tất cả qua worker với tiến độ xem được, không bao giờ chạy trong request của trình duyệt.
- **Phụ thuộc Rust đổi nhanh**: khóa `Cargo.lock`, nâng cấp theo đợt nhỏ có CI xanh; không nâng cấp theo cảm hứng.

## 7. Định hướng sau 1.0

Những hướng này được cân nhắc ngay khi 1.0 ra mắt, nhưng không thuộc cam kết 1.0: bộ soạn thảo văn bản cộng tác (office suite), chat nội bộ kiểu Talk, chia sẻ liên máy chủ (federation), native mobile app, hệ plugin với API mở rộng, mã hoá đầu-cuối-cuối cho không gian riêng tư.
