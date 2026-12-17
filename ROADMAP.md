# ZentBase — Lộ trình sản phẩm

ZentBase là một nền tảng tự host hợp nhất hai loại nhu cầu mà ngày nay thường phải chạy hai hệ thống riêng: **quản lý tệp và chia sẻ** (hướng Nextcloud) và **quản lý dữ liệu có cấu trúc** (hướng NocoDB). Toàn bộ được viết lại bằng Rust từ con số không, không mang theo mã nguồn của hai dự án gốc, chỉ mang lại những gì chúng làm tốt nhất.

Tài liệu này mô tả trình tự phát triển đầy đủ và tiêu chí nghiệm thu của từng giai đoạn, **không gắn với mốc thời gian cụ thể**. Một giai đoạn chỉ được coi là hoàn tất khi mọi tiêu chí nghiệm thu của nó đều đạt; giai đoạn sau chỉ mở khi giai đoạn trước đã đóng.

## 1. Tầm nhìn

- **Một nơi cho cả tệp và dữ liệu.** Người dùng upload tài liệu, chia sẻ cho đồng nghiệp, đồng thời quản lý các bảng dữ liệu (kho, dự án, nhân sự, thống kê…) ngay trên cùng giao diện; bản ghi dữ liệu và tệp đính kèm liên kết chặt với nhau thay vì sống ở hai thế giới riêng.
- **Đơn giản khi vận hành.** Một binary Rust, một PostgreSQL, một thư mục tệp (hoặc kho S3-compatible). Không cần dàn dựng hàng chục container để có một hệ thống dùng được.
- **Nhanh và nhẹ.** Giao diện render phía server (Askama + HTMX), không framework SPA; thao tác phản hồi cục bộ, tải nhẹ, dùng tốt trên mạng di động và máy tính cấu hình thấp.
- **Bảo mật mặc định.** Đăng nhập bằng tên người dùng / email và mật khẩu; mật khẩu được băm Argon2id, không bao giờ lưu hoặc ghi log dạng thô; phiên đăng nhập được quản lý chặt trong cơ sở dữ liệu.
- **Phân quyền xuyên suốt.** Mọi tài nguyên — base, bảng, dạng xem, tệp, thư mục — nằm trong một mô hình quyền thống nhất, được kiểm tra tập trung ở một tầng duy nhất của mã nguồn.

Phiên bản 1.0 gom quản lý tệp và quản lý dữ liệu có cấu trúc vào một hệ thống tự host được. Bản 2.0 kéo dài ranh giới tin cậy và quy mô của nó: mã hoá đầu-cuối cho không gian riêng tư, soạn thảo cộng tác thời gian thực, chat nội bộ, dashboard và báo cáo, tự động hoá quy trình và chia sẻ liên máy chủ — vẫn theo cùng triết lý: ít thành phần, mọi thứ đo được, tự host trọn vẹn.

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
- Mã hoá đầu-cuối (E2EE) cho nội dung người dùng.
- Chia sẻ liên máy chủ (federation).
- Bộ soạn thảo văn bản cộng tác thời gian thực (office suite).
- Native mobile app.
- Hệ thống marketplace / plugin của bên thứ ba.

Trong các mục trên, E2EE, chat và federation được mở lại trong 2.0 (mục 3) — trừ office suite chỉ làm Markdown và marketplace plugin để sau 2.0 (ghi tại mục 8). Riêng client desktop và native mobile app bỏ hẳn: giao diện web là client duy nhất, không làm client native lẫn PWA.

## 3. Phạm vi của bản 2.0

Bản 2.0 tiếp nhận các mục từng bị hoãn ở 1.0 và đặt tiêu chí nghiệm thu rõ ràng cho từng mục — gate G13–G20 ở mục 6.

### Làm trong 2.0 (in scope)

- **Mã hoá đầu-cuối (E2EE)** cho không gian riêng tư: kho tệp riêng tư, bảng dữ liệu riêng tư và phòng chat mật. Máy chủ chỉ thấy ciphertext.
- **Chat nội bộ** kiểu Nextcloud Talk: phòng theo nhóm, kênh theo base, chat trong base/bảng/ghi chú.
- **Soạn thảo Markdown cộng tác** thời gian thực trên tệp trong kho; định dạng văn phòng vẫn chỉ xem trước.
- **Dashboard & báo cáo**: widget số liệu và biểu đồ trên dữ liệu base, cập nhật realtime, xuất PNG / PDF kèm báo cáo định kỳ qua email.
- **Tự động hoá & phê duyệt**: rule theo sự kiện dữ liệu, luồng phê duyệt kèm ủy quyền khi vắng mặt.
- **Chia sẻ liên máy chủ (federation)** giữa các ZentBase instance, qua định danh có chữ ký.
- **Hệ plugin** hai tầng: giao diện mở hoàn toàn, backend whitelist theo cấu hình.

### Không làm trong 2.0 (out of scope)

- Spreadsheet (bảng tính) như một dạng xem của bảng dữ liệu.
- Co-editing DOCX / XLSX — 2.0 chỉ soạn thảo Markdown; định dạng văn phòng vẫn chỉ xem trước.
- Fediverse / ActivityPub.
- Mô hình hoá dữ liệu ngoài chuẩn quan hệ (graph / vector / time-series chuyên sâu).
- Marketplace plugin công khai; backend chỉ chạy những gì chủ hệ thống khai báo.

Các mục này ghi nhận tại mục 8 — chỉ cân nhắc lại khi có nhu cầu thật.

## 4. Nguyên tắc kỹ thuật

1. PostgreSQL là nguồn sự thật duy nhất cho mọi metadata (người dùng, quyền, base, bảng, dạng xem, chỉ mục tệp). Nội dung nhị phân của tệp nằm ở storage layer phía sau một trait thống nhất.
2. Server-rendered + HTMX. JavaScript chỉ tăng cường tương tác; không có framework frontend; mọi trang vẫn dùng được ở mức cơ bản khi JS bị tắt.
3. API-first: mỗi tính năng được làm API trước, giao diện chỉ là một client gọi đúng API nội bộ đó — không có tính năng nào chỉ tồn tại trong UI.
4. Mọi thao tác ghi đều đi qua tầng kiểm tra quyền tập trung; không handler nào tự kiểm tra quyền rời rạc theo kiểu riêng.
5. Migration SQLx theo phiên bản, chạy tự động khi binary khởi động; không bao giờ sửa schema bằng tay ngoài migration.
6. Công việc dài (import, thumbnail, trích xuất nội dung, export) chạy trên worker nền, hàng đợi dựng trên bảng `jobs` trong PostgreSQL với SKIP LOCKED.
7. Realtime dùng SSE (Server-Sent Events); chỉ cân nhắc WebSocket khi xuất hiện nhu cầu hai chiều thực sự.
8. Sau mỗi giai đoạn, main phải là nhánh chạy được; không giữ nhánh "nửa vời" tồn tại lâu.
9. Mọi lỗi phân quyền đều ghi audit log, kể cả khi bị từ chối.

Nguyên tắc 1–9 tiếp tục hiệu lực trong 2.0; các nguyên tắc dưới đây thêm vào cho các giai đoạn 2.0:

10. E2EE là mô hình tin cậy mới, không phải một tuỳ chọn giao diện: tính năng nào ra sau G13 cũng phải dùng được trên nội dung đã mã hoá, không buộc người dùng mở khoá để lấy tính năng.
11. Hạ tầng realtime (SSE + hub theo phòng) là mặt bàn chung: soạn thảo, chat, presence, đồng bộ ăn theo, không dựng thêm kênh riêng cho từng tính năng.
12. Giao diện web là client duy nhất của ZentBase: không làm client native lẫn PWA, không thêm endpoint riêng theo nền tảng — mọi tính năng phải dùng tốt ngay trong trình duyệt và qua API công khai.
13. Khoá E2EE chỉ tồn tại trong bộ nhớ client: server không thấy, không ghi log, không rơi vào backup.
14. Tính năng chỉ được coi hoàn tất khi có smoke test tương ứng chạy trong `scripts/`, đúng như 1.0 đã làm với G1–G12.

## 5. Kiến trúc đích (tóm tắt)

- **Axum** làm HTTP layer, **Askama** render HTML, **HTMX** xử lý tương tác cục bộ, **Alpine.js** (bản CSP) cho trạng thái UI nhỏ phía client: chủ đề sáng tối, xác nhận biểu mẫu nguy hiểm, presence realtime.
- **SQLx** truy cập PostgreSQL với migration versioned; truy vấn runtime ưu tiên prepared statement, truy vấn compile-time dùng ở những chỗ cần an toàn tuyệt đối.
- Storage: trait `FileStore` với hai hiện thực — `LocalStore` (mặc định, thư mục trên đĩa) và `S3Store` (tuỳ chọn, API S3-compatible).
- Worker nền: cùng binary, có thể chạy chung hoặc tách process; hàng đợi dựa trên PostgreSQL.
- Quan sát: tracing có cấu trúc ra stdout, endpoint metrics Prometheus, healthcheck nông (process sống) và sâu (DB + storage còn hoạt động).

Phần 2.0 bổ sung trên cùng nền:

- **Realtime hub theo phòng** trở thành mặt bàn chung: presence (G7), chat (G14), soạn thảo (G15), số liệu dashboard (G16), sự kiện cho rule tự động hoá (G17) đều nghe từ đó; không dựng thêm kênh riêng song song.
- **Khoá E2EE** sinh và lưu ở client (WebCrypto trên trình duyệt); server chỉ giữ bản bọc công khai và ciphertext — chi tiết tại G13.
- **Dashboard / báo cáo**: widget đọc dữ liệu qua đúng tầng quyền hiện có, biểu đồ SVG render phía server, tổng hợp tính trước trên worker, cập nhật qua hub realtime.
- **Federation** chỉ mở một lối vào: endpoint `/.well-known/zentbase` và chữ ký Ed25519 giữa các máy chủ đã biết nhau.
- **Plugin giao diện** chạy trong CSP chặt như hệ thống chính; backend plugin khai báo trong cấu hình, không tải động từ nơi khác.

## 6. Các giai đoạn phát triển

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

- [x] Mọi giai đoạn G1–G12 đều đóng với đủ tiêu chí nghiệm thu.
- [x] Người lạ làm theo tài liệu dựng được hệ thống từ số không trong một buổi chiều mà không cần hỏi gì.
- [x] Hai locale không còn chuỗi lệch; giao diện được rà trên cả điện thoại và máy tính cho mọi màn hình chính.
- [x] Backup / restore kiểm chứng; cập nhật binary từ bản trước sang bản sau chạy trơn qua migration.
- [x] Công cụ nhập từ NocoDB và Nextcloud chạy được với bộ dữ liệu mẫu thật.

### G13 — Mã hoá đầu-cuối (E2EE) cho không gian riêng tư

**Mục tiêu:** với nội dung riêng tư, máy chủ vận hành không thể đọc được — kể cả khi có toàn quyền truy cập DB và storage.

**Công việc chính:**

- Cặp khoá người dùng sinh ở client (WebCrypto trên trình duyệt); khoá riêng không bao giờ rời thiết bị, server chỉ giữ bản công khai kèm fingerprint hiển thị để người dùng đối chiếu.
- "Không gian riêng tư": thư mục tệp riêng và bảng riêng của mỗi người dùng; khoá dữ liệu (DEK) sinh ngẫu nhiên cho từng không gian, bọc bằng khoá công khai chủ sở hữu và mỗi người được chia sẻ.
- Mã hoá nội dung và tên tệp; server vẫn thấy kích thước, thời gian và số lượng — ghi rõ giới hạn này trong tài liệu.
- Thu hồi thiết bị: thêm thiết bị mới phải xác nhận từ thiết bị đã có; thu hồi khiến thiết bị đó không giải được nội dung mới.
- Trang quản lý khoá: danh sách thiết bị, thu hồi, xuất bản sao lưu khoá (bắt buộc xác nhận đã lưu khi bật E2EE lần đầu).
- Thuật toán nằm sau một trait crypto duy nhất để có thể thay đổi; mọi luồng được bài test xác minh.
- Backup server không chứa khoá; tài liệu nói thẳng: mất khoá = mất dữ liệu, không có cửa sau.

**Tiêu chí nghiệm thu:**

- [x] Dump toàn bộ PostgreSQL + thư mục storage, soi bằng công cụ ngoài: không suy ra được nội dung riêng tư.
- [x] Đổi mật khẩu không ảnh hưởng nội dung riêng tư (khoá không đặt trên mật khẩu).
- [x] Thu hồi thiết bị cũ khiến thiết bị đó không mở được nội dung sau thời điểm thu hồi.
- [x] Smoke test 2.0-G13 chạy trong `scripts/`.

### G14 — Chat nội bộ

**Mục tiêu:** trao cứu nhóm không phải rời hệ thống — thay thế nhu cầu Nextcloud Talk.

**Công việc chính:**

- Phòng: trò chuyện 1-1, nhóm, và kênh gắn với base; thành viên và quyền dùng lại hệ role hiện có, không dựng bảng quyền mới.
- Tin nhắn: text, đính tệp từ kho, @mention; đã xem / chưa đọc; sửa trong vòng 5 phút; lịch sử tải theo khối.
- Realtime qua đúng hub SSE của G7 — không mở kênh mới; presence ai đang gõ.
- Phòng riêng tư: nội dung mã hoá theo G13; server chỉ thấy ciphertext và metadata tối thiểu.
- Thông báo: gộp vào hệ thống thông báo hiện có (badge, email).
- Lưu trữ: bảng `chat_rooms` / `chat_messages`; tìm kiếm dùng FTS của PostgreSQL và lọc quyền trước khi trả kết quả.
- Giao diện theo design system và i18n hiện có; hoạt động ở mức đọc khi JS tắt.

**Tiêu chí nghiệm thu:**

- [x] Hai trình duyệt nhắn tin thấy nhau trong ~1 giây; presence đúng người đang gõ.
- [x] Phòng riêng tư: dump DB không đọc được nội dung (chung bài test với G13).
- [x] Tìm kiếm không trả tin nhắn của phòng người dùng không có quyền xem.
- [x] Smoke test 2.0-G14.

### G15 — Soạn thảo Markdown cộng tác

**Mục tiêu:** nhiều người viết chung một tệp Markdown, thời gian thực, không giẫm chân.

**Công việc chính:**

- CRDT cho văn bản viết bằng Rust thuần, tập thao tác nhỏ (chèn / xoá / nhảy con trỏ); hội tụ không phụ thuộc thứ tự mạng.
- Trình soạn thảo dạng hai ô (soạn | xem) mở từ preview; tự lưu 2 giây; từng lần lưu là một version tệp như G5 đã có.
- Con trỏ và lựa chọn của người khác hiển thị màu riêng; presence qua hub realtime.
- Tệp riêng tư: soạn thảo vẫn chạy trên client đã mở khoá; những gì lên server vẫn là ciphertext.
- Mất kết nối lâu: tự tải lại và hoà lại; không bao giờ mất chữ người dùng đang gõ.
- Xuất .md nguyên văn khi tải về; CSP giữ nguyên — không chạy script từ nội dung.

**Tiêu chí nghiệm thu:**

- [x] Hai trình duyệt soạn cùng tệp, hội tụ trong ~1 giây, không mất ký tự nào trong 10 phút gõ liên tục.
- [x] Tắt JS: tệp vẫn xem được (chỉ không soạn thảo được).
- [x] Smoke test 2.0-G15.

### G16 — Dashboard & báo cáo

**Mục tiêu:** dữ liệu trong base nhìn được tổng quan và xu hướng ngay trong hệ thống — không phải xuất ra Excel mới vẽ được đồ.

**Công việc chính:**

- Trang dashboard gắn với từng base, mỗi người một bố cục riêng: sắp widget trên lưới bằng kéo thả HTMX, cấu hình lưu theo người dùng như metadata dạng xem của G4.
- Loại widget: số (count / sum / avg / min / max), nhóm theo trường (cột / thanh ngang), chuỗi thời gian theo ngày – tháng – năm, tỉ lệ (đơn / chồng), bảng top-N; vẽ SVG render phía server, không dùng thư viện chart ngoài.
- Bộ lọc dùng đúng bộ lọc của dạng xem (G4); mỗi widget đè thêm được bộ lọc riêng — không học cú pháp mới.
- Đúng quyền hiện có: widget chỉ thấy bản ghi người xem có quyền; dashboard chia sẻ qua link chỉ đọc dùng cơ chế của G4.
- Số liệu cập nhật realtime qua đúng hub SSE của G7: bản ghi đổi thì widget đổi trong ~1 giây, không tải lại trang.
- Bảng lớn: tổng hợp tính trước trên worker (theo lịch, hoặc khi số bản ghi đổi vượt ngưỡng); mở trang chỉ đọc kết quả sẵn — không widget nào quét trực tiếp bảng lớn.
- Bảng riêng tư: widget trên nội dung E2EE tính ở client sau khi mở khoá; server chỉ thấy ciphertext (nguyên tắc 10).
- Xuất dashboard ra PNG / PDF kèm số liệu tại thời điểm xuất; đặt lịch gửi báo cáo định kỳ qua email trên worker hiện có.

**Tiêu chí nghiệm thu:**

- [x] Dashboard trên bảng 100 nghìn dòng mở dưới 2 giây nhờ tổng hợp tính sẵn, không quét trực tiếp khi mở trang.
- [x] Widget không lộ số liệu của bản ghi người xem không có quyền (kiểm tra bằng tài khoản bị giới hạn).
- [x] Hai trình duyệt mở cùng dashboard, một phía sửa bản ghi — widget phía kia cập nhật trong ~1 giây.
- [x] Smoke test 2.0-G16.

### G17 — Tự động hoá & luồng phê duyệt

**Mục tiêu:** dữ liệu tự vận hành — việc lặp lại do rule lo, việc nhạy cảm có người duyệt thứ hai.

**Công việc chính:**

- Rule theo sự kiện: bản ghi tạo / sửa / xoá, tệp upload, mention trong chat; điều kiện dựng lại bằng đúng bộ lọc của dạng xem (G4), không học cú pháp mới.
- Hành động: gửi thông báo / email, gọi webhook, cập nhật trường, tạo bản ghi; chạy trên worker hiện có với giới hạn tần suất và retry như webhook G8.
- Chống chạy loạn: rule đụng rule bị chặn bằng giới hạn độ sâu chuỗi; nhật ký từng lần chạy; tắt từng rule ngay trên giao diện.
- Luồng phê duyệt gắn với thao tác nhạy cảm (xoá nhiều bản ghi, đổi cấu trúc bảng, thu hồi khoá thiết bị): bước chờ người duyệt, ủy quyền khi vắng mặt, hết hạn tự chuyển người dự phòng.
- Trang "việc chờ tôi": mọi phê duyệt đang chờ ở một nơi, duyệt / từ chối kèm lý do; kết quả báo qua hệ thống thông báo hiện có.
- Mọi lượt duyệt, ủy quyền và lần chạy rule đều ghi audit log.

**Tiêu chí nghiệm thu:**

- [x] Rule mẫu (tạo bản ghi → gửi thông báo + webhook) chạy đúng không cần ai can thiệp; rule lỗi liên tục tự tắt sau đủ số lần retry.
- [x] Phê duyệt: hành động chỉ chạy khi đúng người có quyền xác nhận; ủy quyền vắng mặt chuyển đúng người dự phòng.
- [x] Hai rule móc nhau không chạy vô hạn.
- [x] Smoke test 2.0-G17.

### G18 — Chia sẻ liên máy chủ (federation)

**Mục tiêu:** hai ZentBase chia sẻ cho nhau không qua dịch vụ trung gian nào.

**Công việc chính:**

- Mỗi máy chủ có cặp khoá Ed25519; `/.well-known/zentbase` công khai metadata và khoá công khai.
- Chia sẻ tệp / bảng qua liên kết có chữ ký; bên nhận kiểm tra chữ ký trước khi chấp nhận.
- Chỉ hoạt động giữa các máy chủ đã khai báo lẫn nhau trong cấu hình (whitelist); không tự kết nối lạ.
- Đồng bộ trạng thái chia sẻ hai chiều; thu hồi lan tới bên kia; mọi giao dịch ghi audit ở cả hai đầu.
- Major version phải khớp; khác major từ chối kèm thông báo rõ. Nội dung riêng tư (E2EE) không federate.

**Tiêu chí nghiệm thu:**

- [x] Hai instance thật chia sẻ bảng chỉ đọc hoạt động đúng quyền đã cấu hình.
- [x] Thu hồi chia sẻ bên phát sinh có hiệu lực bên nhận trong ~1 phút.
- [x] Smoke test 2.0-G18 dựng hai server thật.

### G19 — Hệ plugin

**Mục tiêu:** mở rộng được mà không mở cửa cho mã lạ.

**Công việc chính:**

- Hai tầng tách bạch: plugin giao diện (khai báo màu, logo, bố cục qua cấu hình — CSP không đổi, không nạp JS ngoài) và plugin backend (một entry cấu hình trỏ binary / script có sẵn trên máy chủ, chạy trong worker hiện có, không tải động từ mạng).
- Mỗi plugin backend có tài khoản API riêng, quyền riêng, và audit entry riêng; chậm thì worker chịu, không treo UI.
- Không có marketplace; chỉ chủ hệ thống khai báo. Tài liệu hướng dẫn viết cả hai tầng.
- Plugin không thể chạm vào nội dung E2EE (không có khoá).

**Tiêu chí nghiệm thu:**

- [x] Plugin giao diện đổi chủ đề màu + logo, CSP giữ nguyên như trước.
- [x] Plugin backend bị chậm / treo không làm nghẽn trang web.
- [x] Smoke test 2.0-G19.

### G20 — Hoàn thiện & phát hành 2.0

**Mục tiêu:** biến 2.0 từ tập tính năng thành sản phẩm phát hành được.

**Công việc chính:**

- [x] Đóng gói toàn bộ smoke tests 2.0 (G13–G19) vào `scripts/smoke_2_0.sh` chạy bằng một lệnh, kèm bài nâng cấp 1.x → 2.0 không mất dữ liệu.
- [x] Tài liệu: bật E2EE (kèm cảnh báo mất khoá), dựng dashboard và báo cáo định kỳ, khai báo federation, viết plugin; nâng cấp từ 1.x (`docs/e2ee.md`, `docs/dashboards.md`, `docs/federation.md`, `docs/plugins.md`, `docs/upgrade-2.md`, `docs/chat.md`, `docs/automation.md`).
- [x] Migration tự động 1.x → 2.0; E2EE tắt mặc định, người dùng tự bật từng không gian.
- [x] Demo data bổ sung: phòng chat mẫu + kênh gắn base, tệp riêng tư mẫu, rule tự động hoá mẫu, cấu hình plugin mẫu (`scripts/demo_data.py` sinh `scripts/plugins.demo.json`).
- [x] Đo lại baseline p95 theo tài liệu hiệu năng (đạt mọi ngưỡng, không thao tác nào suy giảm so với 1.0); cập nhật tài liệu vận hành (backup giờ gồm cảnh báo không có khoá).
- [x] Phát hành: ảnh multi-arch cho amd64 và arm64 (workflow `image.yml` đã có từ G12, chạy theo tag `v*`).

**Tiêu chí nghiệm thu (định nghĩa "bản 2.0 chính thức"):**

- [x] Mọi giai đoạn G13–G19 đóng với đủ tiêu chí nghiệm thu.
- [x] Người lạ dựng được 2.0 từ tài liệu trong một buổi, không cần hỏi.
- [x] Nâng cấp thật từ 1.x sang 2.0 không mất dữ liệu và không mất cấu hình người dùng.
- [x] Không có tính năng 2.0 nào bắt người dùng tắt E2EE mới dùng được.

## 7. Rủi ro chính và cách tiếp cận

- **Engine formula / lookup / rollup**: viết interpreter riêng an toàn (không eval tuỳ ý), bắt đầu với bộ hàm nhỏ, mở dần theo nhu cầu thật; mọi biểu thức chạy trong giới hạn thời gian và độ sâu.
- **Xung đột cộng tác thời gian thực**: chọn mô hình đơn giản trước (last-write-wins cho ô, khóa mềm cho bản ghi) thay vì CT phức tạp; chỉ nâng cấp khi dữ liệu thực tế đòi hỏi.
- **Preview đa định dạng**: mở chỉ từ từ — ảnh, PDF, văn bản trước; mỗi định dạng mới phải có bài test và giới hạn tài nguyên riêng để tránh lộ lỗ hổng xử lý file.
- **Import / export dữ liệu lớn**: tất cả qua worker với tiến độ xem được, không bao giờ chạy trong request của trình duyệt.
- **Phụ thuộc Rust đổi nhanh**: khóa `Cargo.lock`, nâng cấp theo đợt nhỏ có CI xanh; không nâng cấp theo cảm hứng.

Rủi ro đặc thù 2.0:

- **E2EE là con dao hai lưỡi**: đúng nghĩa đầu-cuối thì mất khoá là mất dữ liệu, không có cửa sau. Đối sách: cảnh báo bắt buộc khi bật, xuất bản sao lưu khoá, và smoke test dump-DB phải chứng minh server mù.
- **CRDT soạn thảo**: chọn thư viện thuần Rust còn non trẻ. Đối sách: viết bộ fuzz nhỏ trong smoke test, giữ tập thao tác nhỏ, và soạn thảo nằm sau chat (G15 sau G14) để hạ tầng realtime đã chín.
- **Widget tổng hợp ép DB**: dashboard trên bảng lớn dễ kéo chậm cả hệ thống. Đối sách: tổng hợp tính trước trên worker theo lịch hoặc ngưỡng thay đổi, mở trang chỉ đọc kết quả sẵn, giới hạn khoảng thời gian truy vấn của widget.
- **Federation giữa các bản khác nhau**: khó đảm bảo mọi kết hợp. Đối sách: chỉ cho phép cùng major version, từ chối kèm thông báo rõ.
- **Rule tự động hoá chạy lan**: rule đụng rule có thể sinh vòng lặp hoặc lũy hành động. Đối sách: giới hạn độ sâu chuỗi, nhật ký từng lần chạy, tắt ngay rule bất thường. Phê duyệt vẫn là hành động nhạy cảm: bắt buộc người thứ hai có quyền xác nhận, mọi lượt ghi audit.
- **Plugin backend chạy trên máy chủ**: điểm nóng bảo mật. Đối sách: whitelist trong cấu hình, tài khoản riêng, không tải động, không chạm khoá E2EE.

## 8. Định hướng sau 2.0

Những hướng được cân nhắc sau khi 2.0 phát hành, không thuộc cam kết 2.0:

- App desktop, mobile native và PWA — ZentBase chỉ có giao diện web; cân nhắc lại chỉ khi có yêu cầu thật từ người dùng.
- Spreadsheet (bảng tính) như một dạng xem của bảng dữ liệu.
- Co-editing DOCX / XLSX (office suite đầy đủ) — 2.0 chỉ soạn thảo Markdown.
- Marketplace plugin công khai; backend vẫn chỉ chạy những gì chủ hệ thống khai báo.
- Giao diện power user: lệnh nhanh, thuật sĩ tự động hoá, ma trận báo cáo.
- Fediverse / ActivityPub; đồng bộ với máy chủ ngoài hệ sinh thái ZentBase.
- Mô hình hoá dữ liệu ngoài chuẩn quan hệ (graph / vector / time-series chuyên sâu).
