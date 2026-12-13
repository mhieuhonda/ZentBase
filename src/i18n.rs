//! i18n (G12): hai locale vi / en.
//!
//! Thiết kế kiểu gettext: chuỗi tiếng Việt **chính là khóa**. VI trả về nguyên
//! bản (identity), EN tra dictionary một lần duy nhất khi request bắt đầu.
//! Ưu điểm: mọi grep / smoke test của các gate trước vẫn hoạt động trên bản VI;
//! người dịch chỉ thấy những gì thật sự khác tiếng Anh.
//!
//! Chuẩn hoá khi tra EN:
//! - Viền quanh thông điệp được gọt: "  Lỗi.  " tra được "  Lỗi.  ".
//! - Thêm "..." ở cuối khi thiếu: "Đang tải" tra được "Đang tải…" (và ngược lại).
//!
//! Ngôn ngữ của request chốt một lần ở middleware: preference người dùng
//! (`users.locale`) > cookie `zb_lang` > `Accept-Language`. Kết quả đặt vào
//! task-local để mọi tầng phía dưới (handler, template, thông báo) đọc cùng
//! một giá trị.

use std::cell::RefCell;

tokio::task_local! {
    static LANG: RefCell<Lang>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Lang {
    #[default]
    Vi,
    En,
}

impl Lang {
    /// Mã lowercase chuẩn — dùng cho cookie, thuộc tính `lang` của html.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Vi => "vi",
            Lang::En => "en",
        }
    }

    /// Đối chiếu mã; chấp nhận tiền tố kiểu "en-GB" / "vi-VN" / "vn".
    pub fn parse(code: &str) -> Option<Lang> {
        let lower = code.trim().to_ascii_lowercase();
        match lower.as_str() {
            "vi" | "vn" => Some(Lang::Vi),
            "en" => Some(Lang::En),
            _ if lower.starts_with("vi-") || lower.starts_with("vn-") => Some(Lang::Vi),
            _ if lower.starts_with("en-") => Some(Lang::En),
            _ => None,
        }
    }
}

/// Chạy future với ngôn ngữ đã chốt cho request này.
pub async fn set_for_request<F, R>(lang: Lang, f: F) -> R
where
    F: std::future::Future<Output = R>,
{
    LANG.scope(RefCell::new(lang), f).await
}

/// Ngôn ngữ hiệu lực của request hiện tại; ngoài request thì VI.
pub fn current() -> Lang {
    LANG.try_with(|l| *l.borrow()).unwrap_or_default()
}

/// Dịch chuỗi VI theo ngôn ngữ hiện tại.
/// VI: trả nguyên bản. EN: tra dictionary, thiếu thì trả nguyên bản
/// (không chết trang; chuỗi lạ vẫn đọc được tiếng Việt).
pub fn tr(s: &str) -> String {
    match current() {
        Lang::Vi => s.to_owned(),
        Lang::En => match en_lookup(s) {
            Some(t) => t.to_owned(),
            None => s.to_owned(),
        },
    }
}

/// Tra EN cho khóa VI đã chuẩn hoá; None khi không có trong dictionary.
fn en_lookup(raw: &str) -> Option<&'static str> {
    // Chuẩn hoá: gọt viền; thử cả biến thể có / không "…" ở cuối.
    let key = raw.trim();
    let owned_a = format!("{key}…");
    let owned_b = format!("{key}...");
    let mut candidates: Vec<&str> = vec![key];
    if let Some(base) = key.strip_suffix('…') {
        candidates.push(base);
    }
    candidates.push(owned_a.as_str());
    candidates.push(owned_b.as_str());
    for k in &candidates {
        if let Ok(i) = EN.binary_search_by(|(kh, _)| (*kh).cmp(k)) {
            return Some(EN[i].1);
        }
    }
    None
}

/// Filter Askama: `{{ ""|langcode }}` — mã ngôn ngữ hiện tại ("vi" / "en"),
/// dùng cho thuộc tính lang của html.
#[allow(dead_code)]
#[askama::filter_fn]
pub fn langcode<D: std::fmt::Display>(_: D, _: &dyn askama::Values) -> askama::Result<String> {
    Ok(current().code().to_owned())
}

/// Filter Askama: `{{ "Lưu"|tr }}` — dịch theo ngôn ngữ của request hiện tại.
/// Hai tham số cố định theo hợp đồng filter của Askama 0.16: input + env.
#[allow(dead_code)]
#[askama::filter_fn]
pub fn tr<T: std::fmt::Display>(s: T, _: &dyn askama::Values) -> askama::Result<String> {
    Ok(tr(&s.to_string()))
}

/// Filter Askama: `{{ "owner"|rolename }}` — tên hiển thị của vai theo ngôn ngữ.
/// Key lạ trả về nguyên key (kể cả khi chưa đăng nhập / DB cũ).
#[allow(dead_code)]
#[askama::filter_fn]
pub fn rolename<K: std::fmt::Display>(key: K, _: &dyn askama::Values) -> askama::Result<String> {
    let owned = key.to_string();
    let vi = match owned.as_str() {
        "owner" => "Chủ sở hữu",
        "admin" => "Quản trị viên",
        "member" => "Thành viên",
        "viewer" => "Người xem",
        other => other,
    };
    Ok(tr(vi))
}

/// Chọn ngôn ngữ cho một request từ dữ liệu có sẵn: preference người dùng,
/// cookie, rồi Accept-Language. Trả về mã để middleware gán task-local.
pub fn resolve(preferred: Option<&str>, cookie: Option<&str>, accept: Option<&str>) -> Lang {
    if let Some(p) = preferred.and_then(Lang::parse) {
        return p;
    }
    if let Some(c) = cookie.and_then(Lang::parse) {
        return c;
    }
    // Accept-Language: "en-GB,en;q=0.9,vi;q=0.8" — lấy ngôn ngữ có điểm cao nhất
    // trong hai lựa chọn; không có thì để mặc định.
    if let Some(header) = accept {
        let mut best: Option<(f32, Lang)> = None;
        for part in header.split(',') {
            let mut seg = part.trim().split(';');
            let tag = seg.next().unwrap_or("").trim();
            let mut q = 1.0f32;
            for param in seg {
                let p = param.trim();
                if let Some(v) = p.strip_prefix("q=") {
                    q = v.trim().parse().unwrap_or(1.0);
                }
            }
            if let Some(lang) = Lang::parse(tag) {
                if q > 0.0 && best.map(|(bq, _)| q > bq).unwrap_or(true) {
                    best = Some((q, lang));
                }
            }
        }
        if let Some((_, lang)) = best {
            return lang;
        }
    }
    Lang::default()
}

// ---------------------------------------------------------------------------
// Dictionary VI → EN, sắp xếp theo chuỗi VI để binary_search.
// Cập nhật bằng scripts/i18n_add.py khi có chuỗi mới.
// ---------------------------------------------------------------------------

#[rustfmt::skip]
static EN: &[(&str, &str)] = &[
("(Không có giá trị)", "(No value)"),
("(dòng đơn) và các trường hệ thống (thời điểm tạo / sửa, người tạo / sửa). Thêm trường khác sau khi tạo.", "(single line) plus system fields (created / updated time, created / updated by). Add more fields after creation."),
(". Thu hồi token không đăng xuất phiên trình duyệt.", ". Revoking a token does not log out browser sessions."),
("1 bảng", "1 table"),
("1 phút trước", "1 minute ago"),
("1-1, nhóm và kênh gắn base — không cần rời hệ thống.", "Direct, group and base channels — without leaving the system."),
("API token", "API token"),
("API token cá nhân (zt_…)", "Personal API token (zt_…)"),
("API token không hợp lệ, đã thu hồi hoặc hết hạn", "Invalid, revoked or expired API token"),
("Ai", "Who"),
("Ai làm gì, với đối tượng nào, khi nào và từ đâu — chỉ người có quyền mới xem được.", "Who did what, to which target, when and from where — visible to admins only."),
("Album", "Album"),
("Album chưa có ảnh công khai.", "Album has no public photos."),
("Album còn trống — gom ảnh từ thư viện ở dưới.", "Album is empty — pick photos from the library below."),
("Album mới", "New album"),
("Album được chia sẻ qua ZentBase — chỉ đọc", "Album shared via ZentBase — read only"),
("Android", "Android"),
("Authorization: Bearer zt_…", "Authorization: Bearer zt_…"),
("Ba", "Three"),
("Ban kỹ thuật, dự án Z…", "Tech team, project Z…"),
("Base", "Base"),
("Base của bạn", "Your bases"),
("Base “{{name}}” đã được tạo.", "Base “{{name}}” created."),
("Base, bảng và bản ghi — quản lý dữ liệu có cấu trúc.", "Bases, tables and records — structured data management."),
("Biểu mẫu", "Form"),
("Biểu mẫu gửi quá nhanh hoặc đã quá hạn. Hãy mở lại trang rồi điền lại.", "The form was submitted too fast or has expired. Reopen the page and try again."),
("Bài viết", "Post"),
("Báo cáo lỗi từng dòng:", "Per-row error report:"),
("Bình chọn", "Vote"),
("Bình luận", "Comments"),
("Bình luận của bản ghi", "Record comments"),
("Bình luận mới", "New comment"),
("Bình luận này đã bị xoá.", "This comment was deleted."),
("Bình luận về tệp", "File comments"),
("Bình luận đầu tiên của bạn", "Your first comment"),
("Bạn chưa xác nhận đã lưu bản sao lưu khoá. Không xác nhận thì không nên tiếp tục dùng E2EE.", "You have not confirmed the key backup is saved. Do not keep using E2EE before confirming."),
("Bạn chắc chứ?", "Are you sure?"),
("Bạn gửi quá nhanh. Hãy đợi vài phút rồi thử lại.", "You are sending too fast. Wait a few minutes and try again."),
("Bạn không có quyền tạo base.", "You cannot create bases."),
("Bạn không có quyền tạo link chia sẻ.", "You cannot create share links."),
("Bạn đang đăng nhập bằng một email khác. Hãy đăng xuất rồi đăng nhập bằng đúng email được mời, hoặc mở lại đường link sau khi đã đăng nhập đúng.", "You are logged in with a different email. Log out and log in with the invited email, or reopen the link after logging in correctly."),
("Bản ghi", "Record"),
("Bản ghi cũ hơn →", "Older records →"),
("Bản ghi không tồn tại hoặc đã bị xoá.", "Record not found or deleted."),
("Bản ghi mới nhất", "Newest records"),
("Bản ghi đang sống", "Live records"),
("Bản ghi đã bị người khác sửa từ lúc bạn mở panel. Kiểm tra lại giá trị mới rồi lưu, hoặc chọn “Ghi đè thay đổi”.", "Someone else changed this record after you opened the panel. Review the new values before saving, or choose “Overwrite changes”."),
("Bản ghi đã bị xoá tạm — khôi phục ngay để dùng lại.", "Record is soft-deleted — restore it to use again."),
("Bản ghi đã bị xoá.", "Record has been deleted."),
("Bản ghi đã bị xóa vĩnh viễn và không thể khôi phục.", "Record purged and cannot be restored."),
("Bản ghi đã được ghi qua biểu mẫu công khai.", "Record submitted via the public form."),
("Bản gốc", "Original"),
("Bản sao lưu khoá đã sẵn sàng — tải về và lưu ở nơi an toàn, sau đó xác nhận.", "The key backup is ready — download it, store it somewhere safe, then confirm."),
("Bảng", "Table"),
("Bảng mới có một trường chính", "A new table gets one main field"),
("Bảng trong base", "Tables in this base"),
("Bảo quản", "Steward"),
("Bảy", "Seven"),
("Bật E2EE trên thiết bị này", "Enable E2EE on this device"),
("Bật link chia sẻ chỉ đọc", "Enable read-only share link"),
("Bật riêng tư", "Enable privacy"),
("Bật riêng tư mã hoá nội dung phòng; thành viên cần mở khoá trên thiết bị của mình. Tiếp tục?", "Enabling privacy encrypts the room content; members must unlock on their own device. Continue?"),
("Bắt đầu gõ — mọi thay đổi tự lưu sau 2 giây…", "Start typing — changes auto-save after 2 seconds…"),
("Bắt đầu import", "Start import"),
("Bắt đầu phiên upload chia khối", "Start chunked upload session"),
("Bỏ chọn", "Unselect"),
("Bỏ chọn hết để gỡ toàn bộ tệp đính kèm.", "Unselect all to remove every attachment."),
("Bỏ khỏi album", "Remove from album"),
("Bỏ lọc", "Clear filter"),
("Bỏ nhóm", "Ungroup"),
("Bỏ sắp xếp", "Unsort"),
("Bỏ thư mục vào thùng rác", "Move folder to trash"),
("Bỏ vào thùng rác", "Move to trash"),
("Bộ lọc — chồng lên nhau, tất cả cùng áp dụng", "Filters — stacked, all applied together"),
("CN", "Sun"),
("Chat", "Chat"),
("Checkbox", "Checkbox"),
("Chi tiết", "Detail"),
("Chia sẻ", "Share"),
("Chia sẻ album chỉ đọc", "Share read-only album"),
("Chia sẻ bằng link", "Share via link"),
("Chia sẻ cho người khác qua link chỉ đọc", "Share with others via a read-only link"),
("Chia sẻ chỉ đọc", "Read-only share"),
("Chiều cao hàng", "Row height"),
("Cho phép nhập qua link chia sẻ công khai", "Allow submitting via the public link"),
("Chrome", "Chrome"),
("Chuyển", "Move"),
("Chuyển sang nhóm", "Switch group"),
("Chuẩn bị gì, ai tham dự…", "What to prepare, who joins…"),
("Chào mừng, {{name}}!", "Welcome, {{name}}!"),
("Chép link", "Copy link"),
("Chưa chọn trường nhập — cấu hình trong phần cấu hình của dạng xem.", "No input fields selected — configure them in the view config."),
("Chưa chọn tệp .ics để nhập.", "No .ics file selected for import."),
("Chưa có album nào — tạo album đầu tiên ở trên.", "No albums yet — create the first one above."),
("Chưa có base nào — tạo base đầu tiên ở trên.", "No bases yet — create the first one above."),
("Chưa có bình luận nào.", "No comments yet."),
("Chưa có bản sao lưu khoá.", "No key backup yet."),
("Chưa có bảng nào trong base này.", "No tables in this base yet."),
("Chưa có lần import nào.", "No imports yet."),
("Chưa có mô tả.", "No description."),
("Chưa có phòng nào — bắt đầu một cuộc trò chuyện ở dưới.", "No rooms yet — start a conversation below."),
("Chưa có thiết bị nào đăng ký khoá.", "No device has registered a key yet."),
("Chưa có thông báo nào.", "No notifications yet."),
("Chưa có tin nhắn nào — gửi tin đầu tiên.", "No messages yet — send the first one."),
("Chưa có token nào. Token giúp hệ thống khác gọi API thay bạn.", "No tokens yet. Tokens let other systems call the API as you."),
("Chưa có tài khoản?", "No account yet?"),
("Chưa có tài khoản? Đăng ký", "No account yet? Sign up"),
("Chưa có tệp nào trong thư mục này.", "No files in this folder yet."),
("Chưa có webhook nào.", "No webhooks yet."),
("Chưa gắn tệp nào.", "No files attached yet."),
("Chấp nhận lời mời", "Accept invitation"),
("Chỉ cho phép tải xuống", "Download only"),
("Chỉnh sửa", "Edit"),
("Chọn một phòng để bắt đầu", "Pick a room to start"),
("Chọn tệp từ kho", "Pick files from storage"),
("Chờ xác nhận", "Pending"),
("Chủ sở hữu", "Owner"),
("Chủ tệp chỉ cho phép tải xuống.", "The owner allows download only."),
("Các lần bạn được @nhắc trong bình luận của bản ghi và tệp.", "Times you were @mentioned in record and file comments."),
("Các phiên bản", "Versions"),
("Có", "Yes"),
("Công thức", "Formula"),
("Công ty", "Company"),
("Cùng một từ khoá trên bản ghi, tệp, ghi chú và lịch — kết quả lọc theo quyền của bạn.", "One keyword across records, files, notes and events — results filtered by your permissions."),
("Cảm ơn bạn đã gửi!", "Thanks for your submission!"),
("Cấu hình", "Configure"),
("Cấu hình dạng xem đã khóa, chỉ quản trị viên được sửa", "View config is locked; admins only"),
("Cấu hình này chỉ áp cho riêng bạn — không ảnh hưởng người khác.", "This config applies only to you — others are unaffected."),
("Cập nhật", "Updated"),
("Cột hiển thị", "Visible columns"),
("Danh sách", "List"),
("Danh sách phòng chat", "Chat room list"),
("Danh sách thành viên", "Member list"),
("Danh sách thông báo", "Notification list"),
("Danh sách thư mục", "Folder list"),
("Danh sách trường", "Field list"),
("Danh sách trường của bảng", "Fields of this table"),
("Di chuyển", "Move"),
("Dung lượng", "Size"),
("Dòng thời gian", "Timeline"),
("Dòng thời gian hoạt động", "Activity timeline"),
("Dòng thời gian tệp", "File timeline"),
("Dòng đơn", "Single line"),
("Dùng tên người dùng hoặc email đã đăng ký.", "Use your registered username or email."),
("Dạng xem", "View"),
("Dạng xem của bảng", "Table views"),
("Dạng xem này có link công khai chỉ đọc", "This view has a public read-only link"),
("Dạng xem này đã bị khóa cấu hình; chỉ quản trị viên được sửa.", "This view's config is locked; admins only."),
("Dời đến", "Move to"),
("Dữ liệu", "Data"),
("E2EE chưa bật. Bật tại trình duyệt này — cặp khoá sinh và giữ trong trình duyệt, không bao giờ gửi lên máy chủ.", "E2EE is off. Enable it in this browser — the key pair is generated and kept in the browser, never sent to the server."),
("E2EE đang bật trên tài khoản của bạn.", "E2EE is enabled on your account."),
("Edge", "Edge"),
("Email", "Email"),
("Email không đúng định dạng.", "Invalid email address."),
("Email đã được sử dụng.", "Email already in use."),
("English", "English"),
("Fingerprint", "Fingerprint"),
("Fingerprint là 16 ký tự đầu SHA-256 của khoá công khai — đối chiếu trên từng thiết bị để phát hiện khoá lạ. Thiết bị mới phải được một thiết bị đã xác nhận bọc lại khoá.", "The fingerprint is the first 16 hex chars of the public key SHA-256 — compare it on each device to spot an unknown key. A new device must have its key wrapped by an already-verified device."),
("Firefox", "Firefox"),
("Ghi chú", "Notes"),
("Ghi chú của bạn", "Your notes"),
("Ghi chú mới", "New note"),
("Ghi lại", "Record"),
("Ghi qua biểu mẫu công khai", "Submit through the public form"),
("Ghi đè thay đổi", "Overwrite changes"),
("Giá trị", "Value"),
("Giảm dần ↓", "Descending ↓"),
("Giới hạn và rủi ro", "Limits and risks"),
("Gắn tệp đính kèm", "Attach files"),
("Gọn", "Compact"),
("Gợi ý", "Hint"),
("Gửi", "Submit"),
("Gửi bình luận", "Post comment"),
("Hai", "Two"),
("Hiển thị", "Show"),
("Hoàn tất", "Complete"),
("Hoàn tất phiên upload", "Complete upload session"),
("Hoạt động", "Activity"),
("Huỷ", "Cancel"),
("Huỷ phiên upload", "Abort upload session"),
("Hành động", "Action"),
("Hãy sao chép ngay — link không được hiển thị lại lần nữa.", "Copy it now — the link is never shown again."),
("Hôm nay", "Today"),
("Hôm qua", "Yesterday"),
("Hướng", "Direction"),
("Hết hạn", "Expires"),
("Họp nhóm, deploy, nghỉ lễ…", "Team meeting, deploy, holiday…"),
("Họp tuần, ý tưởng sản phẩm…", "Weekly sync, product ideas…"),
("Hủy", "Cancel"),
("IP", "IP"),
("Job gần đây", "Recent jobs"),
("Kanban", "Kanban"),
("Kanban cần chọn trường nhóm (single select hoặc người dùng) trong phần cấu hình.", "Kanban needs a group field (single select or user) in the config."),
("Kho hàng, Dự án A…", "Warehouse, Project A…"),
("Kho tệp", "Files"),
("Kho tệp của bạn còn trống — hãy tải tệp lên ở trang Tệp trước.", "Your file storage is empty — upload files on the Files page first."),
("Khóa", "Keys"),
("Khóa E2EE", "E2EE keys"),
("Khôi phục", "Restore"),
("Khôi phục bản ghi", "Restore record"),
("Khôi phục ghi chú", "Restore note"),
("Khôi phục phiên bản", "Restore version"),
("Khôi phục phiên bản cũ", "Restore old version"),
("Khôi phục phiên bản tệp", "Restore file version"),
("Khôi phục thư mục", "Restore folder"),
("Khôi phục tệp", "Restore file"),
("Khôi phục từ thùng rác", "Restore from trash"),
("Không", "No"),
("Không bắt buộc", "Optional"),
("Không có bản ghi nào khớp bộ lọc.", "No entries match the filter."),
("Không có bản ghi nào khớp.", "No matching records."),
("Không có bản xem trước cho loại tệp này — hãy tải xuống để mở.", "No preview for this file type — download it to open."),
("Không có bảng", "No table"),
("Không có dữ liệu.", "No data."),
("Không có ghi chú nào khớp.", "No matching notes."),
("Không có giá trị để tính max", "No value to compute max"),
("Không có giá trị để tính min", "No value to compute min"),
("Không có gì để hiển thị.", "Nothing to show."),
("Không có kết quả.", "No results."),
("Không có nhãn", "No label"),
("Không có phiên bản này", "No such version"),
("Không có phiên nào.", "No sessions."),
("Không có quyền", "No permission"),
("Không có quyền chia sẻ", "No permission to share"),
("Không có quyền truy cập", "No access"),
("Không có quyền tải tệp lên", "No permission to upload"),
("Không có sự kiện nào khớp.", "No matching events."),
("Không có tin nhắn nào khớp.", "No matching messages."),
("Không có tài nguyên", "No such resource"),
("Không có tệp nào khớp (tệp của bạn và tệp bạn được phép quản lý).", "No matching files (yours and those you manage)."),
("Không dựng được lịch của tháng này.", "Could not build this month's calendar."),
("Không gian làm việc của bạn đang được xây dựng theo lộ trình.", "Your workspace is being built along the roadmap."),
("Không gửi được", "Could not send"),
("Không gửi được biểu mẫu.", "Could not submit the form."),
("Không khôi phục được phiên bản", "Could not restore version"),
("Không lặp", "No recurrence"),
("Không lặp lại", "No recurrence"),
("Không rõ", "Unknown"),
("Không thu hồi được", "Could not revoke"),
("Không tìm thấy trang", "Page not found"),
("Không tạo được chia sẻ", "Could not create share"),
("Không đọc được nội dung.", "Could not read the content."),
("Kiểu dạng xem", "View type"),
("Kênh", "Channel"),
("Kênh gắn base", "Channel for a base"),
("Kích hoạt", "Activate"),
("Kích hoạt lại", "Reactivate"),
("Kích hoạt lại thành viên", "Reactivate member"),
("Kết quả", "Results"),
("Link chia sẻ chỉ hiển thị một lần — hãy lưu lại:", "The share link is shown only once — save it:"),
("Link chia sẻ chỉ hiện một lần — hãy lưu lại:", "The share link is shown only once — save it:"),
("Link chia sẻ không tồn tại hoặc đã thu hồi", "Share link not found or revoked"),
("Link mời cho", "Invite link for"),
("Link này đã ngừng hoạt động.", "This link is no longer active."),
("Linux", "Linux"),
("Liên kết bản ghi", "Record link"),
("Lưu", "Save"),
("Lưu cấu hình", "Save config"),
("Lưu hiển thị", "Save display"),
("Lưu trữ, tổ chức và chia sẻ tệp với nhóm.", "Store, organize and share files with your team."),
("Lưu tuỳ chọn hiển thị", "Save display options"),
("Lưới", "Grid"),
("Lượt gửi", "Submissions"),
("Lượt tải xuống", "Downloads"),
("Lần cuối dùng", "Last used"),
("Lịch", "Calendar"),
("Lịch cần chọn trường ngày (date / datetime) trong phần cấu hình.", "Calendar needs a date field (date / datetime) in the config."),
("Lọc", "Filter"),
("Lỗi dòng", "Row error"),
("Lời mời không hợp lệ", "Invalid invitation"),
("Lời mời sự kiện qua ZentBase", "Event invitation via ZentBase"),
("Lời mời vào ZentBase", "Invitation to ZentBase"),
("Markdown, tìm kiếm tức thì và chia sẻ theo link.", "Markdown, instant search and link sharing."),
("Máy chủ vẫn thấy kích thước tệp, thời gian, số lượng và cấu trúc thư mục (không thấy tên). Mất khoá = mất dữ liệu — không có cửa sau, kể cả cho quản trị viên. Backup máy chủ không chứa khoá.", "The server still sees file sizes, timestamps, counts and folder structure (not names). Lose the keys = lose the data — there is no backdoor, not even for the admin. Server backups contain no keys."),
("Mã hoá đầu-cuối cho không gian riêng tư. Máy chủ không đọc được nội dung — kể cả khi có toàn quyền DB và storage.", "End-to-end encryption for private spaces. The server cannot read the content — even with full DB and storage access."),
("Mô tả", "Description"),
("Mất kết nối — đang thử lại; những gì bạn gõ vẫn được giữ lại.", "Connection lost — retrying; everything you type is kept."),
("Mật khẩu", "Password"),
("Mật khẩu hiện tại", "Current password"),
("Mật khẩu hiện tại không đúng.", "Current password is incorrect."),
("Mật khẩu không đúng.", "Wrong password."),
("Mật khẩu mới", "New password"),
("Mật khẩu mới chưa đạt chính sách: ít nhất 10 ký tự và tránh mật khẩu phổ biến.", "New password does not meet the policy: at least 10 characters, avoid common passwords."),
("Mật khẩu mới và ô xác nhận không khớp.", "New password and confirmation do not match."),
("Mật khẩu quá dài (tối đa 128 ký tự).", "Password too long (128 characters max)."),
("Mật khẩu quá phổ biến, hãy chọn mật khẩu khó đoán hơn.", "Password is too common — pick something harder to guess."),
("Mỗi ngày", "Every day"),
("Mỗi tháng", "Every month"),
("Mỗi tuần", "Every week"),
("Mời thành viên", "Invite member"),
("Mời thành viên mới", "Invite a new member"),
("Mở", "Open"),
("Mở bảng", "Open table"),
("Mở ghi chú →", "Open notes →"),
("Mở kho tệp →", "Open files →"),
("Mở lịch →", "Open calendar →"),
("Mở phòng 1-1", "Open direct room"),
("Mở phòng bên trái, hoặc tạo phòng mới — tin nhắn realtime qua kênh SSE, tìm kiếm dùng FTS, và phòng riêng tư được mã hoá đầu-cuối.", "Open a room on the left or create a new one — realtime over SSE, FTS search, and private rooms end-to-end encrypted."),
("Mở thô", "Open raw"),
("Mở ảnh →", "Open photos →"),
("Ngày", "Date"),
("Ngày 1 không dựng được.", "Could not build day 1."),
("Ngôn ngữ", "Language"),
("Ngôn ngữ hiển thị áp cho riêng bạn — trang công khai (đăng nhập, chia sẻ) cùng theo lựa chọn này.", "The display language applies only to you — public pages (login, sharing) follow this choice too."),
("Người dùng", "User"),
("Người phụ trách", "Owner"),
("Người sửa", "Updated by"),
("Người sửa cuối", "Last updated by"),
("Người tạo", "Created by"),
("Người xem", "Viewer"),
("Người {n}", "Person {n}"),
("Người đang cùng sửa", "Editing together"),
("Nhóm", "Group"),
("Nhóm chat vận hành", "Ops chat group"),
("Nhấn vào ảnh để mở ảnh gốc. Trang này chỉ đọc — người nhận không sửa được album.", "Click a photo to open the original. This page is read-only — recipients cannot edit the album."),
("Nhấn để sửa", "Click to edit"),
("Nhập / xuất", "Import / export"),
("Nhập / xuất iCal", "Import / export iCal"),
("Nhập iCal", "Import iCal"),
("Nhập mật khẩu để mở link chia sẻ.", "Enter the password to open the share link."),
("Nhập tin nhắn… @username để nhắc ai đó", "Type a message… @username to mention someone"),
("Nhập ít nhất 2 ký tự để tìm.", "Type at least 2 characters to search."),
("Nhật ký", "Audit log"),
("Nhật ký kiểm tra", "Audit log"),
("Nhắc ai", "Mention someone"),
("Năm", "Year"),
("Năm nay", "This year"),
("Nền tảng khác", "Other platform"),
("Nội dung thô (inline)", "Raw content (inline)"),
("Nội dung được bảo vệ bằng mật khẩu", "Content protected by a password"),
("POST /api/v1/webhooks", "POST /api/v1/webhooks"),
("Phiên bản", "Versions"),
("Phiên đang hoạt động", "Active sessions"),
("Phiên đăng nhập đã hết hạn — hãy đăng nhập lại.", "Your session has expired — please log in again."),
("Phòng chat", "Chat rooms"),
("Phòng họp A / link họp", "Meeting room A / meeting link"),
("Phòng mới", "New room"),
("Phòng riêng tư — mã hoá đầu-cuối", "Private room — end-to-end encrypted"),
("Phòng riêng tư: nội dung được mã hoá trên trình duyệt trước khi lên server — cần JavaScript để soạn tin.", "Private room: content is encrypted in the browser before reaching the server — JavaScript is required to compose."),
("Phạm vi", "Scope"),
("Phần trăm", "Percent"),
("Quay lại chat", "Back to chat"),
("Quá nhiều lần thử. Hãy đợi vài phút rồi dùng lại đường link.", "Too many attempts. Wait a few minutes before using the link again."),
("Quá nhiều lần thử. Hãy đợi vài phút rồi thử lại.", "Too many attempts. Wait a few minutes and try again."),
("Quá nhiều lần thử. Hãy đợi vài phút rồi đăng ký lại.", "Too many attempts. Wait a few minutes before signing up again."),
("Quá nhiều lần thử. Hãy đợi vài phút rồi đăng nhập lại.", "Too many attempts. Wait a few minutes and try again."),
("Quản lý tài khoản, vai và lời mời vào hệ thống.", "Manage accounts, roles and invitations."),
("Quản trị", "Admin"),
("Quản trị viên", "Admin"),
("Rộng", "Wide"),
("Rời phòng", "Leave room"),
("Safari", "Safari"),
("Sai", "False"),
("Sao chép", "Copy"),
("Sao chép thư mục", "Copy folder"),
("Sao chép đến", "Copy to"),
("Soạn thảo", "Edit"),
("Soạn thảo cần JavaScript. Nội dung tệp vẫn đọc được bên dưới và ở trang xem trước.", "Editing needs JavaScript. The file content is still readable below and on the preview page."),
("Sáu", "Six"),
("Sản phẩm, Đơn hàng…", "Products, Orders…"),
("Sắp xếp — chồng theo thứ tự, id luôn là khóa phụ", "Sort — stacked in order, id always the tiebreaker"),
("Số bản ghi", "Records"),
("Số bảng", "Tables"),
("Số lượng", "Count"),
("Số nguyên", "Integer"),
("Số ngày", "Days"),
("Số ngày có hiệu lực", "Valid days"),
("Số thập phân", "Decimal"),
("Số tiền", "Amount"),
("Số ảnh", "Photos"),
("Sửa", "Edit"),
("Sửa đổi", "Modified"),
("Sự kiện", "Events"),
("Sự kiện mới", "New event"),
("Sự kiện trong khoảng (đã mở rộng lặp lại)", "Events in range (recurrence expanded)"),
("Sự kiện, lặp lại, khách mời qua link, iCal.", "Events, recurrence, guest links, iCal."),
("T2", "Mon"),
("T3", "Tue"),
("T4", "Wed"),
("T5", "Thu"),
("T6", "Fri"),
("T7", "Sat"),
("Tag", "Tags"),
("Thao tác", "Actions"),
("Thao tác ghi chú", "Note actions"),
("Thao tác này không thể hoàn tác.", "This action cannot be undone."),
("Thao tác thư mục", "Folder actions"),
("Thao tác tệp", "File actions"),
("Thiết bị", "Device"),
("Thiết bị không tồn tại hoặc đã bị thu hồi.", "Device not found or already revoked."),
("Thiết bị này", "This device"),
("Thu hồi", "Revoke"),
("Thu hồi link", "Revoke link"),
("Thu hồi link chia sẻ", "Revoke share link"),
("Thu hồi thiết bị này? Khoá các không gian sẽ được quay; thiết bị không đọc được nội dung mới sau thời điểm này.", "Revoke this device? Space keys will be rotated; the device cannot read new content after this point."),
("Thu hồi token không đăng xuất phiên trình duyệt.", "Revoking a token does not log out browser sessions."),
("Thành công", "Success"),
("Thành viên", "Members"),
("Tháng ba", "March"),
("Tháng bảy", "July"),
("Tháng chín", "September"),
("Tháng hai", "February"),
("Tháng không hợp lệ", "Invalid month"),
("Tháng mười", "October"),
("Tháng mười hai", "December"),
("Tháng mười một", "November"),
("Tháng một", "January"),
("Tháng này", "This month"),
("Tháng năm", "May"),
("Tháng sau →", "Next month →"),
("Tháng sáu", "June"),
("Tháng tám", "August"),
("Tháng tư", "April"),
("Thêm", "Add"),
("Thêm / bỏ ảnh vào album", "Add / remove photos in album"),
("Thêm bản ghi", "Add record"),
("Thêm phiên bản mới", "Add new version"),
("Thêm phiên bản tệp", "Add file version"),
("Thêm thành viên (username)", "Add member (username)"),
("Thêm trường", "Add field"),
("Thêm webhook", "Add webhook"),
("Thêm ảnh vào album", "Add photos to album"),
("Thông báo", "Notifications"),
("Thông tin", "Profile"),
("Thông tin đăng nhập không đúng.", "Incorrect login details."),
("Thông tin đăng nhập và các phiên đang hoạt động.", "Login details and active sessions."),
("Thùng rác", "Trash"),
("Thùng rác thư mục", "Folder trash"),
("Thư mục", "Folder"),
("Thư mục cha", "Parent folder"),
("Thư mục mới", "New folder"),
("Thư viện", "Gallery"),
("Thư viện Tất cả ảnh", "All photos library"),
("Thư viện trống — upload ảnh ở kho tệp, worker sẽ quét trong vòng một phút.", "Library is empty — upload photos in Files, the worker scans within a minute."),
("Thư viện tự động quét từ kho tệp, album chia sẻ chỉ đọc.", "Library auto-scanned from files, read-only shared albums."),
("Thư viện ảnh cần một trường tệp đính kèm — chọn trường thẻ trong phần cấu hình.", "The photo library needs an attachment field — pick the gallery field in the config."),
("Thư viện ảnh cần trường attachment, không phải {}", "Photo library needs an attachment field, not {}"),
("Thường", "Normal"),
("Thất bại", "Failed"),
("Thẻ", "Card"),
("Thẻ thư viện", "Library card"),
("Thời gian", "Time"),
("Thời gian hiển thị theo múi giờ UTC.", "Times shown in UTC."),
("Thời lượng", "Duration"),
("Thời điểm sửa", "Updated at"),
("Thời điểm sửa cuối", "Last updated at"),
("Thời điểm tạo", "Created at"),
("Tin nhắn đã mã hoá — mở khoá trên thiết bị này để đọc.", "Encrypted message — unlock on this device to read."),
("Tin nhắn đã xoá.", "Message deleted."),
("Tiến độ", "Progress"),
("Tiếng Việt", "Tiếng Việt"),
("Token mới — Copy ngay, chỉ hiển thị một lần:", "New token — copy it now, shown only once:"),
("Trang web", "Website"),
("Trình duyệt", "Browser"),
("Trò chuyện 1-1", "Direct chat"),
("Trường", "Field"),
("Trường cho phép nhập", "Fields allowed for input"),
("Trường chính", "Main field"),
("Trưởng nhóm", "Lead"),
("Trạng thái", "Status"),
("Trạng thái phiên upload", "Upload session status"),
("Tài khoản", "Account"),
("Tài khoản của bạn không được phép thực hiện thao tác này. Nếu bạn cho rằng đây là nhầm lẫn, hãy liên hệ người quản trị.", "Your account is not allowed to perform this action. If you believe this is a mistake, contact an admin."),
("Tài liệu", "Document"),
("Tên", "Name"),
("Tên base", "Base name"),
("Tên base cần 1–80 ký tự.", "Base name must be 1–80 characters."),
("Tên bảng", "Table name"),
("Tên bảng cần 1–80 ký tự.", "Table name must be 1–80 characters."),
("Tên dạng xem", "View name"),
("Tên kênh", "Channel name"),
("Tên người dùng", "Username"),
("Tên người dùng chỉ gồm chữ, số, dấu chấm, gạch dưới và gạch ngang.", "Username may only contain letters, digits, dot, underscore and dash."),
("Tên người dùng cần từ 3 đến 32 ký tự.", "Username must be 3–32 characters."),
("Tên người dùng hoặc email", "Username or email"),
("Tên người dùng phải bắt đầu bằng chữ hoặc số.", "Username must start with a letter or digit."),
("Tên người dùng đã được sử dụng.", "Username already taken."),
("Tên phòng", "Room name"),
("Tên phòng nhóm", "Group room name"),
("Tìm", "Search"),
("Tìm kiếm", "Search"),
("Tìm kiếm toàn văn trong các phòng bạn được xem; phòng riêng tư không đánh chỉ mục ở server.", "Full-text search across rooms you can view; private rooms are not indexed server-side."),
("Tìm mọi thứ…", "Search everything…"),
("Tìm theo tên hoặc nội dung", "Search by name or content"),
("Tìm tin nhắn", "Search messages"),
("Tìm toàn cục", "Global search"),
("Tìm trong tin nhắn…", "Search messages…"),
("Tìm trong tiêu đề và nội dung", "Search in title and body"),
("Tìm tệp theo tên", "Search files by name"),
("Tính năng", "Features"),
("Tôi đã lưu bản sao lưu khoá", "I have saved the key backup"),
("Tăng dần ↑", "Ascending ↑"),
("Tư", "Four"),
("Tạo", "Create"),
("Tạo base", "Create base"),
("Tạo base mới", "Create a new base"),
("Tạo bảng", "Create table"),
("Tạo bảng mới", "Create a new table"),
("Tạo ghi chú", "New note"),
("Tạo kênh", "Create channel"),
("Tạo link chia sẻ", "Create share link"),
("Tạo link chia sẻ thư mục", "Create folder share link"),
("Tạo lúc", "Created"),
("Tạo phòng nhóm", "Create group room"),
("Tạo sự kiện", "New event"),
("Tạo thư mục", "New folder"),
("Tạo token", "Create token"),
("Tạo tài khoản và tham gia", "Create account and join"),
("Tạo tài khoản để bắt đầu dùng ZentBase.", "Create an account to start using ZentBase."),
("Tạo webhook", "Create webhook"),
("Tải .md nguyên văn", "Download raw .md"),
("Tải bản sao lưu khoá", "Download key backup"),
("Tải lên", "Upload"),
("Tải lên một tệp", "Upload a file"),
("Tải lại bản sao lưu khoá", "Re-download key backup"),
("Tải phiên bản mới", "Upload new version"),
("Tải thêm bản ghi", "Load more records"),
("Tải tin nhắn cũ hơn", "Load older messages"),
("Tải tệp lên", "Upload files"),
("Tải xuống", "Download"),
("Tất cả", "All"),
("Tất cả ảnh", "All photos"),
("Tắt tạm", "Paused"),
("Tệp", "Files"),
("Tệp / lúc", "files / at"),
("Tệp quá lớn để soạn thảo (giới hạn 2 MB). Vẫn tải về và xem được như thường.", "File is too large to edit (2 MB limit); downloading and viewing still work."),
("Tệp riêng tư — mã hoá đầu-cuối", "Private file — end-to-end encrypted"),
("Tệp riêng tư — mở trình soạn thảo để xem nội dung sau khi mở khoá trên thiết bị này.", "Private file — open the editor to view the content after unlocking on this device."),
("Tệp riêng tư: nội dung được mã hoá trên trình duyệt trước khi lên server — cần mở khoá trên thiết bị này để soạn.", "Private file: content is encrypted in the browser before reaching the server — unlock on this device to edit."),
("Tệp và dữ liệu, một nơi duy nhất.", "Files and data, in one place."),
("Tệp đang ở trong thùng rác — khôi phục trước khi soạn tiếp.", "File is in the trash — restore it before editing."),
("Tệp đang ở trong thùng rác.", "File is in the trash."),
("Tệp đính kèm", "Attachments"),
("Tệp, bảng và bản ghi", "Files, tables and records"),
("Tổng", "Total"),
("Từ khoá trong tin nhắn…", "Keyword in messages…"),
("Từ khoá tìm", "Search keyword"),
("URL", "URL"),
("Vai", "Role"),
("Vai hiện tại của bạn", "Your current role"),
("Vai không hợp lệ.", "Invalid role."),
("Vai trò", "Role"),
("Vô hiệu hoá", "Deactivate"),
("Vô hiệu hoá thành viên", "Deactivate member"),
("Văn bản dài", "Long text"),
("Webhook", "Webhook"),
("Webhook của bạn", "Your webhooks"),
("Windows", "Windows"),
("Windows (cũ)", "Legacy Windows"),
("Xem bản gốc", "View original"),
("Xem trước", "Preview"),
("Xoá", "Delete"),
("Xoá dạng xem", "Delete view"),
("Xoá dạng xem không làm mất bản ghi — chỉ mất cấu hình hiển thị.", "Deleting a view keeps the records — only the display config is lost."),
("Xoá hẳn", "Delete permanently"),
("Xoá lúc", "Deleted"),
("Xoá phòng", "Delete room"),
("Xoá phòng xoá luôn toàn bộ tin nhắn. Tiếp tục?", "Deleting the room deletes all its messages. Continue?"),
("Xoá trường", "Delete field"),
("Xoá vĩnh viễn thư mục", "Delete folder permanently"),
("Xuất CSV", "Export CSV"),
("Xuất toàn bộ sự kiện ra", "Export all events as"),
("Xác nhận mật khẩu mới", "Confirm new password"),
("Yêu cầu không hợp lệ.", "Invalid request."),
("Z", "Z"),
("ZentBase", "ZentBase"),
("ZentBase đã sẵn sàng", "ZentBase is ready"),
("biểu mẫu cần ít nhất một trường nhập", "form needs at least one input field"),
("bạn", "you"),
("bảng", "table"),
("bắt đầu bằng", "starts with"),
("bởi", "by"),
("calendar chỉ dùng được với date / datetime, không phải {}", "calendar works only with date / datetime, not {}"),
("chưa chọn trường", "no field selected"),
("chỉ đọc", "read only"),
("cần chỉ định tệp hoặc thư mục để chia sẻ", "a file or folder must be specified for sharing"),
("cập nhật", "updated"),
("của", "of"),
("grid chỉ nhóm được theo single select hoặc user, không phải {}", "grid groups only by single select or user, not {}"),
("hoặc", "or"),
("hãy đưa thư mục vào thùng rác trước khi xoá vĩnh viễn", "move the folder to trash before deleting permanently"),
("hãy đưa tệp vào thùng rác trước khi xoá vĩnh viễn", "move the file to trash before deleting permanently"),
("iOS", "iOS"),
("kanban chỉ nhóm được theo single select hoặc user, không phải {}", "kanban groups only by single select or user, not {}"),
("không bằng", "not equal"),
("không chứa", "does not contain"),
("không hết hạn", "never expires"),
("không thể chia sẻ thư mục đang ở thùng rác", "cannot share a folder that is in the trash"),
("không thể chia sẻ tệp đang ở thùng rác", "cannot share a file that is in the trash"),
("link chia sẻ không tồn tại hoặc đã thu hồi", "share link not found or revoked"),
("lúc", "at"),
("lớn hơn", "greater than"),
("macOS", "macOS"),
("mười", "ten"),
("mới", "new"),
("ngày không hợp lệ", "invalid day"),
("nhỏ hơn", "less than"),
("phiên bản", "version"),
("tháng không hợp lệ", "invalid month"),
("token chỉ có phạm vi đọc", "token is read-only"),
("trong", "in"),
("trước", "before"),
("tại", "at"),
("và", "and"),
("Ít nhất 10 ký tự, tránh những mật khẩu phổ biến.", "At least 10 characters, avoid common passwords."),
("Ít nhất 10 ký tự, tránh những mật khẩu phổ biến. Sau khi đổi, mọi thiết bị khác sẽ bị đăng xuất.", "At least 10 characters, avoid common passwords. After changing, all other devices are logged out."),
("Ô soạn", "Compose pane"),
("Ô xem", "Preview pane"),
("×", "×"),
("Đa lựa chọn", "Multi select"),
("Đang chia sẻ", "Shared"),
("Đang chạy", "Running"),
("Đang chờ", "Pending"),
("Đang import", "Importing"),
("Đang tạo khoá…", "Generating keys…"),
("Đang tải {{n}} tệp…", "Uploading {{n}} files…"),
("Đang tải…", "Loading…"),
("Đi đến trang đăng nhập", "Go to the login page"),
("Điều hướng tháng", "Month navigation"),
("Điều kiện", "Conditions"),
("Điện thoại", "Phone"),
("Đánh dấu", "Mark"),
("Đánh dấu tất cả đã đọc", "Mark all as read"),
("Đánh dấu đã đọc", "Mark as read"),
("Đã bật riêng tư: khoá phòng được bọc cho từng thiết bị thành viên ngay lần mở kế tiếp.", "Private mode on: the room key is wrapped for each member device on the next open."),
("Đã bỏ album vào thùng rác — ảnh vẫn nằm trong kho tệp.", "Album moved to trash — photos remain in file storage."),
("Đã bỏ ghi chú vào thùng rác.", "Note moved to trash."),
("Đã bỏ sự kiện vào thùng rác.", "Event moved to trash."),
("Đã chọn", "Selected"),
("Đã có tài khoản với email này?", "Already have an account with this email?"),
("Đã có tài khoản?", "Already have an account?"),
("Đã ghi bản ghi mới.", "New record saved."),
("Đã ghi nhận", "Noted"),
("Đã ghi nhận xác nhận sao lưu khoá.", "Key backup confirmation recorded."),
("Đã hiển thị hết.", "All records shown."),
("Đã khôi phục ghi chú.", "Note restored."),
("Đã kích hoạt lại thành viên.", "Member reactivated."),
("Đã lưu ghi chú.", "Note saved."),
("Đã lưu thay đổi.", "Changes saved."),
("Đã nhập {} sự kiện, bỏ qua {}.", "Imported {} events, skipped {}."),
("Đã thu hồi", "Revoked"),
("Đã thu hồi link chia sẻ album.", "Album share link revoked."),
("Đã thu hồi link chia sẻ.", "Share link revoked."),
("Đã thu hồi phiên của thiết bị đó.", "Session for that device revoked."),
("Đã thu hồi thiết bị. Khoá của các không gian liên quan đã được quay; các thiết bị còn lại cần mở lại trang để bọc khoá mới.", "Device revoked. Keys of the affected spaces were rotated; remaining devices need to reopen the page to wrap the new key."),
("Đã tạo album.", "Album created."),
("Đã tạo bản ghi. Đóng panel để thấy nó trong bảng.", "Record created. Close the panel to see it in the table."),
("Đã tạo ghi chú mới.", "New note created."),
("Đã tạo sự kiện.", "Event created."),
("Đã tải tệp lên.", "File uploaded."),
("Đã vô hiệu hoá thành viên và thu hồi mọi phiên đăng nhập của họ.", "Member deactivated and all their sessions revoked."),
("Đã xác nhận", "Verified"),
("Đã đổi mật khẩu. Mọi phiên khác đã bị đăng xuất.", "Password changed. All other sessions were logged out."),
("Đã đổi tên album.", "Album renamed."),
("Đã đổi vai của thành viên.", "Member role updated."),
("Đính kèm", "Attachment"),
("Đính tệp từ kho", "Attach files from storage"),
("Đóng", "Close"),
("Đúng", "True"),
("Đăng ký", "Sign up"),
("Đăng ký bị chặn tạm thời", "Sign-up temporarily blocked"),
("Đăng ký tài khoản", "Create an account"),
("Đăng nhập", "Log in"),
("Đăng nhập bị chặn tạm thời", "Login temporarily blocked"),
("Đăng nhập gần nhất", "Last login"),
("Đăng nhập lúc", "Logged in at"),
("Đăng nhập thất bại", "Login failed"),
("Đăng xuất", "Log out"),
("Đăng xuất mọi thiết bị", "Log out all devices"),
("Đường dẫn", "Path"),
("Đường dẫn bạn truy cập không tồn tại hoặc đã bị di chuyển.", "The path you requested does not exist or has moved."),
("Đường dẫn trong thư mục chia sẻ", "Path inside the shared folder"),
("Đường link mời không tồn tại, đã được sử dụng hoặc đã hết hạn. Hãy liên hệ người quản trị để nhận link mời mới.", "This invite link does not exist, was already used or has expired. Contact an admin for a new link."),
("Đẩy sự kiện tới URL của bạn, ký HMAC-SHA256, tự thử lại khi nhận lỗi.", "Pushes events to your URL, HMAC-SHA256 signed, auto-retries on errors."),
("Đặt hạn mức người dùng", "Set user quota"),
("Đặt quota người dùng", "Set user quota"),
("Địa chỉ", "Address"),
("Đọc một base", "Read one base"),
("Đọc một bản ghi", "Read one record"),
("Đọc một dạng xem", "Read one view"),
("Đọc một ghi chú", "Read one note"),
("Đọc một sự kiện", "Read one event"),
("Đối tượng", "Target"),
("Đổi mật khẩu", "Change password"),
("Đổi mật khẩu thất bại", "Password change failed"),
("Đổi tên", "Rename"),
("Đổi tên / di chuyển thư mục", "Rename / move folder"),
("Đổi tên / di chuyển tệp", "Rename / move file"),
("Đổi vai", "Change role"),
("Độ rộng (px, 40–800)", "Width (px, 40–800)"),
("đang ở thùng rác", "in trash"),
("đã chọn", "selected"),
("đã sửa", "edited"),
("đã xem", "seen"),
("được mời tham gia với vai", "invited to join with role"),
("đọc + ghi", "read + write"),
("Ảnh", "Photos"),
("Ảnh chưa nằm trong album — bấm để thêm vào.", "Photo not in album — click to add."),
("Ảnh trong album", "Photos in album"),
("Ẩn", "Hide"),
("Ẩn cột", "Hide columns"),
("Ứng dụng", "Apps"),
("Ứng dụng · {{name}}", "App · {{name}}"),
("—", "—"),
("— chọn trường —", "— pick a field —"),
("— còn tiếp", "— more"),
("— không —", "— none —"),
("← Base", "← Base"),
("← Quay lại", "← Back"),
("← Quay lại biểu mẫu", "← Back to form"),
("← Tháng trước", "← Previous month"),
("← Tất cả base", "← All bases"),
("← Về dạng xem", "← Back to view"),
("← Về kho tệp", "← Back to files"),
("← Về trang chủ", "← Back to home"),
("← Về xem trước", "← Back to preview"),
("← Về ứng dụng", "← Back to app"),
("← Ảnh", "← Photos"),
("⬇ Xuất .ics", "⬇ Export .ics"),
("＋ Album", "＋ Album"),
("＋ Bản ghi", "＋ Record"),
("＋ Thêm", "＋ Add"),
("＋ Thêm mức sắp xếp", "＋ Add sort"),
("＋ Thêm điều kiện", "＋ Add condition"),
("＋ Thư mục", "＋ Folder"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn en_dict_sorted() {
        let mut last: Option<&str> = None;
        for (vi, _) in EN {
            if let Some(l) = last {
                assert!(l.as_bytes() < vi.as_bytes(), "EN không sắp xếp tại {vi:?}");
            }
            last = Some(vi);
        }
    }

    #[test]
    fn resolve_precedence() {
        assert_eq!(resolve(Some("en"), Some("vi"), None), Lang::En);
        assert_eq!(
            resolve(None, Some("vi"), Some("en;q=0.9, vi;q=0.8")),
            Lang::Vi
        );
        assert_eq!(
            resolve(None, None, Some("en-GB,en;q=0.9,vi;q=0.8")),
            Lang::En
        );
        assert_eq!(resolve(None, None, None), Lang::Vi);
        // Accept-Language không hợp lệ → mặc định VI.
        assert_eq!(resolve(None, None, Some("fr")), Lang::Vi);
    }

    #[tokio::test]
    async fn task_local_switch() {
        assert_eq!(set_for_request(Lang::Vi, async { tr("Lưu") }).await, "Lưu");
        assert_eq!(set_for_request(Lang::En, async { tr("Lưu") }).await, "Save");
        // fallback: chuỗi lạ giữ nguyên.
        assert_eq!(
            set_for_request(Lang::En, async { tr("chuỗi chưa dịch") }).await,
            "chuỗi chưa dịch"
        );
    }
}
