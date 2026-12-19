//! G8 — đặc tả OpenAPI sinh từ code: một bảng endpoint duy nhất vừa dựng tài
//! liệu `GET /api/openapi.json`, vừa là nguồn cho test đối chiếu tự động
//! (mọi endpoint trong đặc tả phải tồn tại thật trong router).

use axum::http::header;
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Value};

/// Một endpoint của đặc tả: method + path + nhóm + mô tả ngắn.
pub struct Ep {
    pub method: &'static str,
    pub path: &'static str,
    pub tag: &'static str,
    pub summary: &'static str,
    /// PH4-13: true = endpoint công khai (không cần phiên/token) —
    /// OpenAPI không khai security bearerAuth cho nó nữa.
    #[allow(dead_code)]
    pub public: bool,
}

/// Toàn bộ REST `/api/v1` — nguồn sự thật duy nhất của đặc tả.
pub const ENDPOINTS: &[Ep] = &[
    // G13 — E2EE
    Ep {
        method: "get",
        path: "/api/v1/e2ee",
        tag: "e2ee",
        summary: "Trạng thái E2EE và danh sách thiết bị",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/devices",
        tag: "e2ee",
        summary: "Đăng ký thiết bị E2EE",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/devices/{id}/revoke",
        tag: "e2ee",
        summary: "Thu hồi thiết bị E2EE",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/devices/{id}/verify",
        tag: "e2ee",
        summary: "Xác nhận thiết bị đang chờ",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/spaces",
        tag: "e2ee",
        summary: "Bật E2EE cho một không gian",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/wrapped-deks",
        tag: "e2ee",
        summary: "Đẩy bản DEK bọc cho thiết bị",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/e2ee/wrapped-deks",
        tag: "e2ee",
        summary: "Danh sách bản DEK bọc",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/backup",
        tag: "e2ee",
        summary: "Lưu bản sao lưu khoá",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/e2ee/backup",
        tag: "e2ee",
        summary: "Tải bản sao lưu khoá",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/e2ee/files",
        tag: "e2ee",
        summary: "Upload tệp ciphertext",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/e2ee/files/{id}",
        tag: "e2ee",
        summary: "Metadata tệp E2EE",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/e2ee/files/{id}/download",
        tag: "e2ee",
        summary: "Tải ciphertext",
        public: false,
    },
    // base
    Ep {
        method: "get",
        path: "/api/v1/bases",
        tag: "base",
        summary: "Danh sách base",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/bases",
        tag: "base",
        summary: "Tạo base",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/bases/{base_id}",
        tag: "base",
        summary: "Đọc một base",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/bases/{base_id}/tables",
        tag: "base",
        summary: "Danh sách bảng của base",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/bases/{base_id}/tables",
        tag: "base",
        summary: "Tạo bảng trong base",
        public: false,
    },
    // bảng / trường
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}",
        tag: "bảng",
        summary: "Danh sách trường của bảng",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/tables/{table_id}",
        tag: "bảng",
        summary: "Đổi tên bảng",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/tables/{table_id}",
        tag: "bảng",
        summary: "Xoá bảng",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/fields",
        tag: "trường",
        summary: "Danh sách trường",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/fields",
        tag: "trường",
        summary: "Thêm trường",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/tables/{table_id}/fields/{field_id}",
        tag: "trường",
        summary: "Xoá trường",
        public: false,
    },
    // bản ghi
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/records",
        tag: "bản ghi",
        summary: "Danh sách bản ghi (lọc, sắp xếp, cursor)",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records",
        tag: "bản ghi",
        summary: "Tạo bản ghi",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records/batch",
        tag: "bản ghi",
        summary: "Tạo hàng loạt",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/records/{record_id}",
        tag: "bản ghi",
        summary: "Đọc một bản ghi",
        public: false,
    },
    Ep {
        method: "put",
        path: "/api/v1/tables/{table_id}/records/{record_id}",
        tag: "bản ghi",
        summary: "Sửa bản ghi",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/tables/{table_id}/records/{record_id}",
        tag: "bản ghi",
        summary: "Bỏ bản ghi vào thùng rác",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records/{record_id}/restore",
        tag: "bản ghi",
        summary: "Khôi phục bản ghi",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records/{record_id}/purge",
        tag: "bản ghi",
        summary: "Xoá hẳn bản ghi",
        public: false,
    },
    // tuỳ chọn hiển thị + tính lại
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/prefs",
        tag: "bảng",
        summary: "Tuỳ chọn hiển thị bảng",
        public: false,
    },
    Ep {
        method: "put",
        path: "/api/v1/tables/{table_id}/prefs",
        tag: "bảng",
        summary: "Lưu tuỳ chọn hiển thị",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/recompute",
        tag: "bảng",
        summary: "Tính lại trường công thức",
        public: false,
    },
    // dạng xem
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/views",
        tag: "dạng xem",
        summary: "Danh sách dạng xem",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/views",
        tag: "dạng xem",
        summary: "Tạo dạng xem",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/views/{view_id}",
        tag: "dạng xem",
        summary: "Đọc một dạng xem",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/views/{view_id}",
        tag: "dạng xem",
        summary: "Sửa cấu hình dạng xem",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/views/{view_id}",
        tag: "dạng xem",
        summary: "Xoá dạng xem",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/views/{view_id}/share",
        tag: "dạng xem",
        summary: "Bật link chia sẻ chỉ đọc",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/views/{view_id}/share",
        tag: "dạng xem",
        summary: "Tắt link chia sẻ",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/views/{view_id}/lock",
        tag: "dạng xem",
        summary: "Khóa / mở khóa cấu hình",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/views/{view_id}/records",
        tag: "dạng xem",
        summary: "Bản ghi theo dạng xem",
        public: false,
    },
    // tệp
    Ep {
        method: "get",
        path: "/api/v1/files",
        tag: "tệp",
        summary: "Danh sách tệp",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files",
        tag: "tệp",
        summary: "Tải lên một tệp",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/search",
        tag: "tệp",
        summary: "Tìm tệp theo tên",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/trash",
        tag: "tệp",
        summary: "Tệp trong thùng rác",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{id}",
        tag: "tệp",
        summary: "Chi tiết tệp",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/files/{id}",
        tag: "tệp",
        summary: "Đổi tên / di chuyển tệp",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/files/{id}",
        tag: "tệp",
        summary: "Bỏ tệp vào thùng rác",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/{id}/copy",
        tag: "tệp",
        summary: "Sao chép tệp",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/{id}/restore",
        tag: "tệp",
        summary: "Khôi phục tệp",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/files/{id}/purge",
        tag: "tệp",
        summary: "Xoá hẳn tệp",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{id}/download",
        tag: "tệp",
        summary: "Tải nội dung tệp",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{id}/raw",
        tag: "tệp",
        summary: "Nội dung thô (inline)",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{id}/thumbnail",
        tag: "tệp",
        summary: "Ảnh thu nhỏ",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{id}/versions",
        tag: "tệp",
        summary: "Các phiên bản",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/{id}/upload",
        tag: "tệp",
        summary: "Tải phiên bản mới",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/{id}/versions/{version}/restore",
        tag: "tệp",
        summary: "Khôi phục phiên bản",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/uploads",
        tag: "tệp",
        summary: "Bắt đầu phiên upload chia khối",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/uploads/{id}",
        tag: "tệp",
        summary: "Trạng thái phiên upload",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/uploads/{id}/complete",
        tag: "tệp",
        summary: "Hoàn tất phiên upload",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/uploads/{id}/abort",
        tag: "tệp",
        summary: "Huỷ phiên upload",
        public: false,
    },
    Ep {
        method: "put",
        path: "/api/v1/files/uploads/{id}/chunks/{idx}",
        tag: "tệp",
        summary: "Gửi một khối",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/export",
        tag: "tệp",
        summary: "Xuất kho tệp (manifest + zip)",
        public: false,
    },
    // thư mục
    Ep {
        method: "get",
        path: "/api/v1/folders",
        tag: "thư mục",
        summary: "Danh sách thư mục",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/folders",
        tag: "thư mục",
        summary: "Tạo thư mục",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/folders/{id}",
        tag: "thư mục",
        summary: "Đổi tên / di chuyển thư mục",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/folders/{id}",
        tag: "thư mục",
        summary: "Thùng rác thư mục",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/folders/{id}/copy",
        tag: "thư mục",
        summary: "Sao chép thư mục",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/folders/{id}/restore",
        tag: "thư mục",
        summary: "Khôi phục thư mục",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/folders/{id}/purge",
        tag: "thư mục",
        summary: "Xoá hẳn thư mục",
        public: false,
    },
    // chia sẻ
    Ep {
        method: "post",
        path: "/api/v1/files/{id}/shares",
        tag: "chia sẻ",
        summary: "Tạo link chia sẻ tệp",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/folders/{id}/shares",
        tag: "chia sẻ",
        summary: "Tạo link chia sẻ thư mục",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/shares",
        tag: "chia sẻ",
        summary: "Danh sách link chia sẻ",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/shares/{id}",
        tag: "chia sẻ",
        summary: "Thu hồi link chia sẻ",
        public: false,
    },
    Ep {
        method: "put",
        path: "/api/v1/admin/members/{user_id}/quota",
        tag: "chia sẻ",
        summary: "Đặt hạn mức người dùng",
        public: false,
    },
    // bình luận + thông báo
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/records/{record_id}/comments",
        tag: "bình luận",
        summary: "Bình luận của bản ghi",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records/{record_id}/comments",
        tag: "bình luận",
        summary: "Gửi bình luận bản ghi",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/records/{record_id}/activity",
        tag: "bình luận",
        summary: "Dòng thời gian bản ghi",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{file_id}/comments",
        tag: "bình luận",
        summary: "Bình luận của tệp",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/files/{file_id}/comments",
        tag: "bình luận",
        summary: "Gửi bình luận tệp",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/files/{file_id}/activity",
        tag: "bình luận",
        summary: "Dòng thời gian tệp",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/comments/{comment_id}",
        tag: "bình luận",
        summary: "Xoá bình luận",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/notifications",
        tag: "thông báo",
        summary: "Danh sách thông báo",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/notifications/read",
        tag: "thông báo",
        summary: "Đánh dấu đã đọc",
        public: false,
    },
    // G14 — chat
    Ep {
        method: "get",
        path: "/api/v1/chat/rooms/{room_id}/devices",
        tag: "chat",
        summary: "Thiết bị E2EE còn sống của phòng chat",
        public: false,
    },
    // Đặc tả tự mô tả
    Ep {
        method: "get",
        path: "/api/openapi.json",
        tag: "hệ thống",
        summary: "Bản đặc tả OpenAPI (JSON)",
        public: false,
    },
    // G8 — token
    Ep {
        method: "get",
        path: "/api/v1/tokens",
        tag: "token",
        summary: "Danh sách API token",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/tokens",
        tag: "token",
        summary: "Tạo token (hiển thị một lần)",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/tokens/{id}",
        tag: "token",
        summary: "Thu hồi token",
        public: false,
    },
    // G8 — webhook
    Ep {
        method: "get",
        path: "/api/v1/webhooks",
        tag: "webhook",
        summary: "Danh sách webhook",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/webhooks",
        tag: "webhook",
        summary: "Tạo webhook",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/webhooks/{id}",
        tag: "webhook",
        summary: "Xoá webhook",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/webhooks/{id}/toggle",
        tag: "webhook",
        summary: "Bật / tắt webhook",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/webhooks/{id}/test",
        tag: "webhook",
        summary: "Gửi sự kiện thử",
        public: false,
    },
    // G17 — rule tự động hoá
    Ep {
        method: "get",
        path: "/api/v1/automation/rules",
        tag: "automation",
        summary: "Danh sách rule tự động hoá",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/automation/rules",
        tag: "automation",
        summary: "Tạo rule theo sự kiện (điều kiện = bộ lọc dạng xem)",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/automation/rules/{id}",
        tag: "automation",
        summary: "Xoá rule",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/automation/rules/{id}/toggle",
        tag: "automation",
        summary: "Bật / tắt rule",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/automation/rules/{id}/runs",
        tag: "automation",
        summary: "Nhật ký lần chạy của rule",
        public: false,
    },
    // G17 — xoá nhiều bản ghi + phê duyệt
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/records/bulk-trash",
        tag: "approval",
        summary: "Xoá nhiều bản ghi (202 khi chờ phê duyệt)",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/approvals",
        tag: "approval",
        summary: "Việc chờ tôi duyệt + yêu cầu tôi gửi",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/approvals/{id}/decision",
        tag: "approval",
        summary: "Duyệt / từ chối kèm lý do",
        public: false,
    },
    // G8 — import
    Ep {
        method: "post",
        path: "/api/v1/tables/{table_id}/import",
        tag: "import",
        summary: "Xếp job import CSV / XLSX / JSON",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/imports/{id}",
        tag: "import",
        summary: "Trạng thái + báo cáo lỗi từng dòng",
        public: false,
    },
    // G8 — export
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/export.csv",
        tag: "export",
        summary: "Xuất bảng ra CSV",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/tables/{table_id}/export.xlsx",
        tag: "export",
        summary: "Xuất bảng ra XLSX",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/bases/{base_id}/export.csv",
        tag: "export",
        summary: "Xuất cả base ra zip CSV + schema",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/bases/{base_id}/export.xlsx",
        tag: "export",
        summary: "Xuất cả base ra XLSX (mỗi bảng một sheet)",
        public: false,
    },
    // G9 — Notes
    Ep {
        method: "get",
        path: "/api/v1/notes",
        tag: "ghi chú",
        summary: "Danh sách ghi chú (tìm kiếm, lọc tag)",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/notes",
        tag: "ghi chú",
        summary: "Tạo ghi chú",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/notes/{id}",
        tag: "ghi chú",
        summary: "Đọc một ghi chú",
        public: false,
    },
    Ep {
        method: "put",
        path: "/api/v1/notes/{id}",
        tag: "ghi chú",
        summary: "Sửa ghi chú",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/notes/{id}",
        tag: "ghi chú",
        summary: "Sửa ghi chú",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/notes/{id}",
        tag: "ghi chú",
        summary: "Bỏ ghi chú vào thùng rác",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/notes/{id}/share",
        tag: "ghi chú",
        summary: "Tạo link chia sẻ ghi chú",
        public: false,
    },
    // G9 — Calendar
    Ep {
        method: "get",
        path: "/api/v1/calendar/events",
        tag: "lịch",
        summary: "Sự kiện trong khoảng (đã mở rộng lặp lại)",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/calendar/events",
        tag: "lịch",
        summary: "Tạo sự kiện",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/calendar/events/{id}",
        tag: "lịch",
        summary: "Đọc một sự kiện",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/calendar/events/{id}",
        tag: "lịch",
        summary: "Sửa sự kiện",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/calendar/events/{id}",
        tag: "lịch",
        summary: "Bỏ sự kiện vào thùng rác",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/calendar/events/{id}/share",
        tag: "lịch",
        summary: "Tạo link mời (khách mời mở link, chỉ đọc)",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/calendar/import",
        tag: "lịch",
        summary: "Nhập iCal (nội dung .ics trong JSON)",
        public: false,
    },
    // G9 — Photos
    Ep {
        method: "get",
        path: "/api/v1/photos/library",
        tag: "ảnh",
        summary: "Thư viện Tất cả ảnh",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/photos/albums",
        tag: "ảnh",
        summary: "Danh sách album",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/photos/albums",
        tag: "ảnh",
        summary: "Tạo album",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/photos/albums/{id}/photos",
        tag: "ảnh",
        summary: "Ảnh trong album",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/photos/albums/{id}/photos",
        tag: "ảnh",
        summary: "Thêm / bỏ ảnh vào album",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/photos/albums/{id}/share",
        tag: "ảnh",
        summary: "Chia sẻ album chỉ đọc",
        public: false,
    },
    // G10 — tìm kiếm toàn cục.
    Ep {
        method: "get",
        path: "/api/v1/search",
        tag: "tìm kiếm",
        summary: "Tìm toàn cục: bản ghi, tệp, ghi chú, sự kiện",
        public: false,
    },
    // G18 — federation: peer whitelist, share đi / nhận.
    Ep {
        method: "get",
        path: "/api/v1/federation/peers",
        tag: "federation",
        summary: "Danh sách máy chủ federation đã khai báo",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/federation/peers",
        tag: "federation",
        summary: "Khai báo máy chủ federation (ghim khoá công khai)",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/federation/peers/{id}",
        tag: "federation",
        summary: "Xoá máy chủ federation khỏi whitelist",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/federation/peers/{id}/ping",
        tag: "federation",
        summary: "Bắt tay hai chiều với máy chủ federation",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/federation/shares",
        tag: "federation",
        summary: "Danh sách chia sẻ đi kèm mã mời",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/federation/shares",
        tag: "federation",
        summary: "Tạo chia sẻ chỉ đọc (bảng / tệp) cho một peer",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/federation/shares/{id}/revoke",
        tag: "federation",
        summary: "Thu hồi chia sẻ đi",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/federation/inbound",
        tag: "federation",
        summary: "Danh sách chia sẻ đã nhận",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/federation/inbound",
        tag: "federation",
        summary: "Chấp nhận mã mời federation",
        public: false,
    },
    Ep {
        method: "delete",
        path: "/api/v1/federation/inbound/{id}",
        tag: "federation",
        summary: "Gỡ chia sẻ đã nhận",
        public: false,
    },
    // G19 — hệ plugin: trạng thái + điều khiển runtime của plugin backend.
    Ep {
        method: "get",
        path: "/api/v1/plugins",
        tag: "plugin",
        summary: "Danh sách plugin backend và lần chạy cuối",
        public: false,
    },
    Ep {
        method: "patch",
        path: "/api/v1/plugins/{name}",
        tag: "plugin",
        summary: "Bật/tắt hoặc cấp lại quyền cho plugin",
        public: false,
    },
    Ep {
        method: "get",
        path: "/api/v1/plugins/{name}/runs",
        tag: "plugin",
        summary: "Nhật ký chạy gần nhất của một plugin",
        public: false,
    },
    Ep {
        method: "post",
        path: "/api/v1/plugins/{name}/run",
        tag: "plugin",
        summary: "Hẹn plugin chạy ngay trong ~5 giây",
        public: false,
    },
];

/// Tham số đường dẫn của một endpoint: các đoạn `{x}`.
fn path_params(path: &str) -> Vec<Value> {
    path.split('/')
        .filter(|seg| seg.starts_with('{') && seg.ends_with('}'))
        .map(|seg| {
            json!({
                "name": &seg[1..seg.len() - 1],
                "in": "path",
                "required": true,
                "schema": { "type": "string" },
            })
        })
        .collect()
}

/// Đặc tả OpenAPI 3.1 dựng hoàn toàn từ bảng ENDPOINTS ở trên.
pub fn spec() -> Value {
    let mut paths = serde_json::Map::new();
    for ep in ENDPOINTS {
        let entry = paths
            .entry(ep.path.to_owned())
            .or_insert_with(|| serde_json::Map::new().into());
        let obj = entry.as_object_mut().unwrap();
        obj.insert(
            ep.method.to_owned(),
            json!({
                "tags": [ep.tag],
                "summary": ep.summary,
                "operationId": format!("{}{}", ep.method, ep.path.replace('/', "_").replace(['{', '}'], "")),
                "parameters": path_params(ep.path),
                // PH4-13: endpoint công khai (public=true) không khai bearerAuth.
                "security": if ep.public { serde_json::Value::Null } else {
                    json!([ { "bearerAuth": [] } ])
                },
                "responses": {
                    "200": { "description": "Thành công" },
                    "401": { "description": "Chưa đăng nhập hoặc token không hợp lệ" },
                    "403": { "description": "Thiếu quyền (kể cả token chỉ-đọc với thao tác ghi)" },
                    "404": { "description": "Không có tài nguyên" },
                },
            }),
        );
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "ZentBase API",
            "version": "1.0.0",
            "description": "REST API của ZentBase — quản lý tệp và dữ liệu cấu trúc. Xác thực bằng phiên cookie hoặc API token (Authorization: Bearer zt_…, scope read / write).",
        },
        "servers": [ { "url": "/" } ],
        "components": {
            "securitySchemes": {
                "bearerAuth": { "type": "http", "scheme": "bearer", "description": "API token cá nhân (zt_…)" },
            },
        },
        "paths": Value::Object(paths),
    })
}

/// Phục vụ đặc tả JSON (công khai, không cần đăng nhập).
pub async fn serve() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(spec())).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    /// Đối chiếu tự động: mọi (method, path) trong đặc tả phải tồn tại thật
    /// trong router — request probe nhận 404/405 khi endpoint không có.
    /// Router dựng với pool "lazy" không nối được, nên handler lỗi 500/401
    /// — miễn không phải 404 / 405 là endpoint sống.
    #[tokio::test]
    async fn dac_ta_khop_voi_router() {
        std::env::set_var("DATABASE_URL", "postgres://nobody:nopass@127.0.0.1:9/none");
        std::env::set_var("ZB_STORAGE_DIR", "/tmp/zb-openapi-test");
        let config = crate::config::Config::from_env().expect("cấu hình");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy(&config.database_url)
            .expect("pool lazy");
        let state = crate::state::AppState {
            pool,
            config: std::sync::Arc::new(config),
            rate_limiter: std::sync::Arc::new(crate::ratelimit::RateLimiter::default()),
            files: std::sync::Arc::new(
                crate::files::FileStore::from_config(
                    &crate::config::Config::from_env().expect("cấu hình"),
                )
                .expect("kho tệp"),
            ),
            hub: std::sync::Arc::new(crate::realtime::Hub::default()),
            meta: std::sync::Arc::new(crate::cache::MetaCache::default()),
            docs: std::sync::Arc::new(crate::web_docs::DocCache::new()),
        };
        let router = crate::routes::router(state);

        let mut missing = vec![];
        for ep in ENDPOINTS {
            let path = ep
                .path
                .replace("{table_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{record_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{view_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{base_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{field_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{user_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{comment_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{file_id}", "00000000-0000-0000-0000-000000000000")
                .replace("{id}", "00000000-0000-0000-0000-000000000000")
                .replace("{version}", "1")
                .replace("{idx}", "0");
            let req = Request::builder()
                .method(ep.method.to_uppercase().as_str())
                .uri(path)
                .header("Authorization", "Bearer zt_probe_sai")
                .body(Body::empty())
                .unwrap();
            let res = router.clone().oneshot(req).await.expect("gửi request");
            if res.status() == StatusCode::NOT_FOUND
                || res.status() == StatusCode::METHOD_NOT_ALLOWED
            {
                missing.push(format!("{} {}", ep.method.to_uppercase(), ep.path));
            }
        }
        assert!(
            missing.is_empty(),
            "đặc tả có endpoint router không có: {missing:?}"
        );
    }

    /// Chiều ngược lại (audit 3-L3): mọi route /api/v1 khai báo trong source
    /// phải có trong đặc tả. Axum 0.8 không lộ API liệt kê route của Router,
    /// nên quét source của các module dựng route: mỗi lời `.route("/api/...")`
    /// (kèm method get/post/… trên cùng biểu thức) là một endpoint thật.
    #[test]
    fn router_khong_co_endpoint_ngoai_dac_ta() {
        let spec: std::collections::HashSet<(String, String)> = ENDPOINTS
            .iter()
            .map(|ep| {
                (
                    ep.method.to_uppercase(),
                    ep.path.trim_matches('/').to_owned(),
                )
            })
            .collect();
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut missing = vec![];
        for entry in std::fs::read_dir(dir).expect("mở thư mục src") {
            let path = entry.expect("đọc mục").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).expect("đọc tập tin nguồn");
            // Các lời .route("/api/...", get(h).post(h)...) có thể trải nhiều
            // dòng: gom cả tệp thành một chuỗi rồi quét từng cặp path + method.
            for line in content.lines() {
                let Some(idx) = line.find("\"/api/") else {
                    continue;
                };
                let rest = &line[idx + 1..];
                let Some(end) = rest.find('"') else {
                    continue;
                };
                let route_path = &rest[..end];
                // Bỏ qua "..." / "/api/…" trong comment minh hoạ — chỉ nhận
                // path thật (không chứa ba chấm).
                if route_path.contains("...") || route_path.contains('…') {
                    continue;
                }
                // Method nằm trong cùng biểu thức .route(...): lấy từ phần sau
                // path tới khi gặp chuỗi khác — quét tiếp các dòng kế cho đủ
                // get/post/put/patch/delete trước dấu `)`.
                let mut chunk = line[idx..].to_owned();
                if !chunk.contains("get(")
                    && !chunk.contains("post(")
                    && !chunk.contains("put(")
                    && !chunk.contains("patch(")
                    && !chunk.contains("delete(")
                {
                    // method ở dòng kế (route nhiều dòng)
                    let follow = content
                        .lines()
                        .skip(content.lines().position(|l| l == line).map_or(0, |p| p + 1))
                        .take(6);
                    for l in follow {
                        chunk.push(' ');
                        chunk.push_str(l.trim());
                        if chunk.contains("get(")
                            || chunk.contains("post(")
                            || chunk.contains("put(")
                            || chunk.contains("patch(")
                            || chunk.contains("delete(")
                        {
                            break;
                        }
                    }
                }
                for m in ["get", "post", "put", "patch", "delete"] {
                    let needle = format!("{m}(");
                    if chunk.contains(&needle) {
                        let key = (m.to_uppercase(), route_path.trim_matches('/').to_owned());
                        if !spec.contains(&key) {
                            missing.push(format!("{} /{}", m.to_uppercase(), route_path));
                        }
                    }
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "router có endpoint /api ngoài đặc tả: {missing:?}"
        );
    }
}
