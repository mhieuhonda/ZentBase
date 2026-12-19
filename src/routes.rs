//! Định tuyến HTTP của ứng dụng.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::Request;
use axum::extract::{ConnectInfo, Form, Path, Query, State};
use axum::http::header::RETRY_AFTER;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::json;
use tower::Layer;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::api;
use crate::api_apps;
use crate::api_chat;
use crate::api_e2ee;
use crate::api_files;
use crate::api_tokens;
use crate::approvals;
use crate::auth::{self};
use crate::authz::{
    self, Access, CurrentUser, DenyReason, ManageMembers, ReadAudit, AUDIT_ACTIONS, MEMBER_MANAGE,
    ROLE_OWNER,
};
use crate::automation;
use crate::brand;
use crate::comments;
use crate::csrf;
use crate::error::AppError;
use crate::export;
use crate::federation;
use crate::i18n;
use crate::imports;
use crate::metrics;
use crate::openapi;
use crate::plugins;
use crate::ratelimit;
use crate::search;
use crate::security;
use crate::state::AppState;
use crate::templates::{
    AccountTemplate, AuditTemplate, AuditView, CompareTemplate, DashboardTemplate, HtmlTemplate,
    InviteAcceptTemplate, InviteInvalidTemplate, LoginTemplate, MemberView, MembersTemplate,
    NotFoundTemplate, NotificationBadgeTemplate, NotificationItem, NotificationsTemplate,
    RegisterTemplate, SessionView, TokenView, UserOption, UserView,
};
use crate::web_apps;
use crate::web_chat;
use crate::web_dashboards;
use crate::web_data;
use crate::web_docs;
use crate::web_e2ee;
use crate::web_files;
use crate::web_search;
use crate::web_views;
use crate::webhooks;

/// Giới hạn dò: tối đa 10 lần đăng nhập và 5 lần đăng ký mỗi 5 phút cho một IP.
const LOGIN_ATTEMPTS: usize = 10;
const REGISTER_ATTEMPTS: usize = 5;
const ATTEMPT_WINDOW: Duration = Duration::from_secs(300);

/// Số dòng mỗi trang audit log; nạp một dòng dư để biết còn trang sau (cursor).
const AUDIT_PAGE_SIZE: i64 = 100;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        // G11: healthcheck sâu (db + migration + storage) cho orchestrator.
        .route("/health/ready", get(health_ready))
        // G11: metrics Prometheus — loopback hoặc Bearer ZB_METRICS_TOKEN.
        .route("/metrics", get(metrics::serve))
        .route("/", get(root))
        // G18 — federation: metadata công khai theo chuẩn well-known.
        .route("/.well-known/zentbase", get(federation::well_known))
        // G18 — trang mời federation (liên kết có chữ ký, công khai).
        .route("/fed/invite/{code}", get(federation::invite_page))
        .route("/login", get(login_page).post(login_submit))
        // G12 — trang so sánh ngắn cho người mới (công khai).
        .route("/compare", get(compare_page))
        .route("/register", get(register_page).post(register_submit))
        .route("/logout", post(logout))
        .route("/logout-all", post(logout_all))
        .route("/app", get(dashboard))
        // G10 — tìm kiếm toàn cục từ ô tìm trên thanh ứng dụng.
        .route("/app/search", get(web_search::search_page))
        .route("/app/account", get(account))
        .route("/app/account/password", post(change_password))
        // G12 — chọn ngôn ngữ giao diện của riêng người dùng.
        .route("/app/account/language", post(set_language))
        // G8 — quản lý API token cá nhân trên trang tài khoản. GET mở lại
        // trang tài khoản (token nằm ở đó) thay vì chết 405 khi dán URL trực tiếp.
        .route(
            "/app/account/tokens",
            get(account).post(api_tokens::token_create_submit),
        )
        // G11 — thu hồi từng thiết bị từ danh sách phiên.
        .route(
            "/app/account/sessions/{id}/revoke",
            post(session_revoke_submit),
        )
        .route(
            "/app/account/tokens/{id}/revoke",
            post(api_tokens::token_revoke_submit),
        )
        // G13 — trang quản lý khoá E2EE.
        .route("/app/keys", get(web_e2ee::keys_page))
        .route(
            "/app/keys/devices/revoke",
            post(web_e2ee::device_revoke_submit),
        )
        .route("/app/keys/backup/ack", post(web_e2ee::backup_ack_submit))
        .route(
            "/app/keys/backup/download",
            get(web_e2ee::backup_download),
        )
        // G8 — trang webhook cá nhân.
        .route(
            "/app/webhooks",
            get(webhooks::page).post(webhooks::create_submit),
        )
        .route("/app/webhooks/{id}/toggle", post(webhooks::toggle_submit))
        .route("/app/webhooks/{id}/delete", post(webhooks::delete_submit))
        .route("/app/webhooks/{id}/test", post(webhooks::test_submit))
        // G17 — rule tự động hoá theo sự kiện.
        .route("/app/automation", get(automation::page))
        .route("/app/automation/create", post(automation::create_submit))
        .route("/app/automation/{id}/toggle", post(automation::toggle_submit))
        .route("/app/automation/{id}/delete", post(automation::delete_submit))
        // G17 — luồng phê duyệt: việc chờ tôi, chính sách, thao tác nhạy cảm.
        .route("/app/approvals", get(approvals::page))
        .route("/app/approvals/decide", post(approvals::decide_submit))
        .route("/app/approvals/policy", post(approvals::policy_save_submit))
        .route(
            "/app/approvals/bulk-trash",
            post(approvals::bulk_trash_submit),
        )
        .route(
            "/app/approvals/device-revoke",
            post(approvals::device_revoke_submit),
        )
        .route("/app/approvals/badge", get(approvals::badge))
        // G18 — chia sẻ liên máy chủ: khai báo peer, share đi / nhận.
        .route("/app/federation", get(federation::page))
        // GET trên peer/inbound mở lại trang federation (danh sách nằm ở đó).
        .route(
            "/app/federation/peers",
            get(federation::page).post(federation::peer_add_submit),
        )
        .route(
            "/app/federation/peers/{id}/remove",
            post(federation::peer_remove_submit),
        )
        .route(
            "/app/federation/peers/{id}/ping",
            post(federation::peer_ping_submit),
        )
        .route(
            "/app/federation/shares",
            post(federation::share_create_submit),
        )
        .route(
            "/app/federation/shares/{id}/revoke",
            post(federation::share_revoke_submit),
        )
        .route(
            "/app/federation/inbound",
            get(federation::page).post(federation::inbound_accept_submit),
        )
        .route(
            "/app/federation/inbound/{id}/remove",
            post(federation::inbound_remove_submit),
        )
        // G2 — quản trị thành viên và audit log, được chặn qua extractor Access<P>.
        .route("/app/admin/members", get(members_page).post(invite_submit))
        .route("/app/admin/members/role", post(role_submit))
        .route("/app/admin/members/activate", post(activate_submit))
        .route("/app/admin/members/deactivate", post(deactivate_submit))
        .route("/app/admin/audit", get(audit_page))
        // G19 — hệ plugin: trang quản trị hai tầng + thao tác web.
        .route("/app/plugins", get(plugins::page))
        .route(
            "/app/plugins/{name}/toggle",
            post(plugins::toggle_submit),
        )
        .route(
            "/app/plugins/{name}/permissions",
            post(plugins::permissions_submit),
        )
        .route("/app/plugins/{name}/run", post(plugins::run_now_submit))
        // G2 — luồng nhận lời mời (công khai qua đường link an toàn).
        .route(
            "/invite/{token}",
            get(invite_page).post(invite_register_submit),
        )
        .route("/invite/{token}/accept", post(invite_accept_submit))
        // G3 — trang web dữ liệu (server-rendered trên cùng tầng data).
        .route(
            "/app/bases",
            get(web_data::bases_page).post(web_data::create_base_submit),
        )
        .route("/app/bases/{base_id}", get(web_data::base_detail_page))
        // GET mở lại trang base (danh sách bảng nằm ở đó) thay vì 405.
        .route(
            "/app/bases/{base_id}/tables",
            get(web_data::base_detail_page).post(web_data::create_table_submit),
        )
        // G4 — dạng xem dữ liệu: bảng chuyển hướng sang view đầu tiên.
        .route("/app/tables/{table_id}", get(web_views::table_redirect))
        .route(
            "/app/tables/{table_id}/views",
            post(web_views::create_view_submit),
        )
        .route("/app/views/{view_id}", get(web_views::view_page))
        .route("/app/views/{view_id}/rows", get(web_views::rows_fragment))
        // G7 — cộng tác thời gian thực: kênh SSE, một dòng grid cho realtime,
        // và tín hiệu khóa mềm (đang sửa bản ghi nào).
        .route("/app/views/{view_id}/events", get(web_views::view_events))
        .route(
            "/app/views/{view_id}/rows/one",
            get(web_views::row_fragment),
        )
        .route(
            "/app/views/{view_id}/presence",
            post(web_views::presence_edit),
        )
        .route(
            "/app/views/{view_id}/config",
            get(web_views::config_page).post(web_views::config_save),
        )
        .route(
            "/app/views/{view_id}/display",
            get(web_views::display_page).post(web_views::display_save),
        )
        .route(
            "/app/views/{view_id}/rename",
            post(web_views::rename_view_submit),
        )
        .route(
            "/app/views/{view_id}/delete",
            post(web_views::delete_view_submit),
        )
        .route(
            "/app/views/{view_id}/lock",
            post(web_views::lock_view_submit),
        )
        .route(
            "/app/views/{view_id}/share",
            post(web_views::share_view_submit),
        )
        .route(
            "/app/views/{view_id}/export.csv",
            get(web_views::export_csv),
        )
        .route(
            "/app/views/{view_id}/panel/close",
            get(web_views::panel_close),
        )
        .route(
            "/app/views/{view_id}/records/new/panel",
            get(web_views::record_new_get).post(web_views::record_new_save),
        )
        .route(
            "/app/views/{view_id}/form/submit",
            post(web_views::form_submit),
        )
        .route(
            "/app/views/{view_id}/records/{record_id}/cell/{field_key}",
            get(web_views::cell_edit_get).post(web_views::cell_save),
        )
        .route(
            "/app/views/{view_id}/records/{record_id}/panel",
            get(web_views::record_panel_get).post(web_views::record_panel_save),
        )
        .route(
            "/app/views/{view_id}/records/{record_id}/move",
            post(web_views::move_record),
        )
        .route(
            "/app/views/{view_id}/records/{record_id}/trash",
            post(web_views::trash_record),
        )
        // G17 — xoá nhiều bản ghi chọn trong lưới (qua phê duyệt nếu vượt ngưỡng).
        .route(
            "/app/views/{view_id}/records/bulk-trash",
            post(web_views::bulk_trash_submit),
        )
        .route(
            "/app/views/{view_id}/records/{record_id}/restore",
            post(web_views::restore_record),
        )
        // G4 — link chia sẻ chỉ đọc và biểu mẫu công khai (không cần đăng nhập).
        .route("/share/{token}", get(web_views::share_page))
        .route("/share/{token}/submit", post(web_views::share_form_submit))
        // G6 — liên kết dữ liệu ↔ tệp: bình luận, dòng thời gian, thông báo.
        .route(
            "/app/tables/{table_id}/records/{record_id}/comments",
            post(web_views::record_comment_submit),
        )
        .route(
            "/app/files/{file_id}/comments",
            post(web_files::file_comment_submit),
        )
        .route(
            "/app/comments/{comment_id}/delete",
            post(web_views::comment_delete_submit),
        )
        .route("/app/notifications", get(notifications_page))
        .route("/app/notifications/read", post(notifications_read_submit))
        .route("/app/notifications/badge", get(notifications_badge))
        // G16 — dashboard & báo cáo: widget tổng hợp, realtime, xuất, báo cáo.
        .route(
            "/app/bases/{base_id}/dashboards",
            get(web_dashboards::dashboard_page).post(web_dashboards::create_dashboard_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}",
            get(web_dashboards::dashboard_detail),
        )
        .route(
            "/app/dashboards/{dashboard_id}/delete",
            post(web_dashboards::delete_dashboard_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/events/{table_id}",
            get(web_dashboards::dashboard_events),
        )
        .route(
            "/app/dashboards/{dashboard_id}/widgets",
            get(web_dashboards::dashboard_redirect).post(web_dashboards::widget_save_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/widgets/{widget_id}",
            get(web_dashboards::widget_data_json),
        )
        .route(
            "/app/dashboards/{dashboard_id}/widgets/{widget_id}/frag",
            get(web_dashboards::widget_fragment),
        )
        .route(
            "/app/dashboards/{dashboard_id}/widgets/{widget_id}/delete",
            post(web_dashboards::widget_delete_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/layout",
            get(web_dashboards::dashboard_redirect).post(web_dashboards::layout_save_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/export/{format}",
            get(web_dashboards::export_dashboard),
        )
        .route(
            "/app/dashboards/{dashboard_id}/reports",
            get(web_dashboards::dashboard_redirect).post(web_dashboards::report_create_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/reports/{report_id}/delete",
            post(web_dashboards::report_delete_submit),
        )
        .route(
            "/app/dashboards/{dashboard_id}/reports/{report_id}/toggle",
            post(web_dashboards::report_toggle_submit),
        )
        // G14 — chat nội bộ: phòng 1-1 / nhóm / kênh base, realtime qua hub G7.
        .route("/app/chat", get(web_chat::chat_page).post(web_chat::create_room_submit))
        .route("/app/chat/search", get(web_chat::search_page))
        .route("/app/chat/badge", get(web_chat::chat_badge))
        .route("/app/chat/rooms/{room_id}", get(web_chat::room_page))
        .route("/app/chat/rooms/{room_id}/events", get(web_chat::room_events))
        .route(
            "/app/chat/rooms/{room_id}/messages",
            get(web_chat::messages_fragment).post(web_chat::send_submit),
        )
        .route(
            "/app/chat/rooms/{room_id}/messages/{message_id}",
            get(web_chat::message_fragment),
        )
        .route(
            "/app/chat/rooms/{room_id}/messages/{message_id}/edit",
            post(web_chat::edit_submit),
        )
        .route(
            "/app/chat/rooms/{room_id}/messages/{message_id}/delete",
            post(web_chat::delete_submit),
        )
        .route("/app/chat/rooms/{room_id}/read", post(web_chat::read_submit))
        .route("/app/chat/rooms/{room_id}/typing", post(web_chat::typing_submit))
        .route("/app/chat/rooms/{room_id}/members", post(web_chat::member_add_submit))
        .route(
            "/app/chat/rooms/{room_id}/members/remove",
            post(web_chat::member_remove_submit),
        )
        .route("/app/chat/rooms/{room_id}/leave", post(web_chat::leave_submit))
        .route("/app/chat/rooms/{room_id}/rename", post(web_chat::rename_submit))
        .route("/app/chat/rooms/{room_id}/delete", post(web_chat::room_delete_submit))
        .route("/app/chat/rooms/{room_id}/private", post(web_chat::private_submit))
        // G3 (cũ) — form ghi bản ghi vẫn dùng được cho bookmark / tích hợp sẵn.
        .route(
            "/app/tables/{table_id}/records",
            post(web_data::create_record_submit),
        )
        .route(
            "/app/tables/{table_id}/records/{record_id}/trash",
            post(web_data::trash_record_submit),
        )
        .route(
            "/app/tables/{table_id}/records/{record_id}/restore",
            post(web_data::restore_record_submit),
        )
        // G5 — trang web kho tệp + link chia sẻ công khai.
        .route("/app/files", get(web_files::files_page))
        // GET mở lại kho tệp (form tải lên nằm ở đó) thay vì 405.
        .route(
            "/app/files/upload",
            get(web_files::files_page)
                .post(web_files::upload_submit)
                // Trần khớp web_files::MAX: vướng 2MB mặc định của axum thì
                // upload lớn luôn 413 dù code chấp nhận đến 256MB.
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route("/app/files/{id}", get(web_files::file_preview_page))
        .route("/app/files/{id}/raw", get(api_files::raw_file))
        .route("/app/files/{id}/thumbnail", get(api_files::thumbnail))
        .route("/app/files/{id}/download", get(api_files::download_file))
        .route(
            "/app/files/{id}/rename",
            post(web_files::rename_file_submit),
        )
        .route("/app/files/{id}/move", post(web_files::move_file_submit))
        .route("/app/files/{id}/copy", post(web_files::copy_file_submit))
        .route("/app/files/{id}/trash", post(web_files::trash_file_submit))
        .route(
            "/app/files/{id}/restore",
            post(web_files::restore_file_submit),
        )
        .route("/app/files/{id}/purge", post(web_files::purge_file_submit))
        .route("/app/files/{id}/share", post(web_files::share_file_submit))
        .route(
            "/app/files/{id}/versions/{version}/restore",
            post(web_files::restore_version_submit),
        )
        // G15 — soạn thảo Markdown cộng tác: trang hai ô, nhật ký CRDT,
        // presence con trỏ và tự lưu qua đúng hub SSE của G7.
        .route("/app/files/{id}/edit", get(web_docs::edit_page))
        .route(
            "/app/files/{id}/doc/ops",
            get(web_docs::ops_index)
                .post(web_docs::ops_submit)
                .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/app/files/{id}/doc/snap",
            post(web_docs::snap_submit)
                .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/app/files/{id}/doc/save",
            post(web_docs::save_submit)
                .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/app/files/{id}/doc/cursor", post(web_docs::cursor_submit))
        .route("/app/files/{id}/doc/events", get(web_docs::doc_events))
        .route(
            "/app/files/{id}/doc/preview",
            post(web_docs::preview_fragment)
                .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/app/folders", post(web_files::create_folder_submit))
        .route(
            "/app/folders/{id}/rename",
            post(web_files::rename_folder_submit),
        )
        .route(
            "/app/folders/{id}/move",
            post(web_files::move_folder_submit),
        )
        .route(
            "/app/folders/{id}/copy",
            post(web_files::copy_folder_submit),
        )
        .route(
            "/app/folders/{id}/trash",
            post(web_files::trash_folder_submit),
        )
        .route(
            "/app/folders/{id}/restore",
            post(web_files::restore_folder_submit),
        )
        .route(
            "/app/folders/{id}/purge",
            post(web_files::purge_folder_submit),
        )
        .route(
            "/app/shares/{id}/revoke",
            post(web_files::revoke_share_submit),
        )
        .route(
            "/f/{token}",
            get(web_files::share_page).post(web_files::share_password_submit),
        )
        .route("/f/{token}/download", get(web_files::share_download))
        // G18 — wire API liên máy chủ /fed/v1 (chữ ký Ed25519, không cookie).
        .merge(federation::fed_router())
        // G19 — plugin giao diện: chủ đề màu + logo cùng nguồn, công khai.
        .merge(brand::router())
        // G8 — toàn bộ REST /api/v1 (có guard scope cho API token).
        .merge(api_routes(state.clone()))
        // G8 — đặc tả OpenAPI sinh từ code (công khai cho công cụ tích hợp).
        .route("/api/openapi.json", get(openapi::serve))
        // G8 — trang import của một bảng + trạng thái job cho HTMX.
        .route(
            "/app/tables/{table_id}/import",
            get(imports::import_page).post(imports::import_submit),
        )
        .route(
            "/app/imports/{id}/status",
            get(imports::job_status_fragment),
        )
        // G9 — Notes, Calendar, Photos (web UI).
        .route(
            "/app/notes",
            get(web_apps::notes_page).post(web_apps::note_create_submit),
        )
        .route("/app/notes/{id}/update", post(web_apps::note_update_submit))
        .route("/app/notes/{id}/trash", post(web_apps::note_trash_submit))
        .route(
            "/app/notes/{id}/restore",
            post(web_apps::note_restore_submit),
        )
        .route("/app/notes/{id}/share", post(web_apps::note_share_submit))
        .route(
            "/app/notes/{id}/unshare",
            post(web_apps::note_unshare_submit),
        )
        .route(
            "/app/calendar",
            get(web_apps::calendar_page).post(web_apps::event_create_submit),
        )
        .route("/app/calendar/export.ics", get(web_apps::calendar_export))
        .route(
            "/app/calendar/import",
            // 3.5: route mặc định 2 MB khiến mốc 20 MB trong handler thành
            // code chết — tệp 3 MB chết ở chunk lỗi 500 trước khi tới check.
            post(web_apps::calendar_import)
                .layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .route(
            "/app/calendar/{id}/trash",
            post(web_apps::event_trash_submit),
        )
        .route(
            "/app/calendar/{id}/share",
            post(web_apps::event_share_submit),
        )
        .route(
            "/app/calendar/{id}/unshare",
            post(web_apps::event_unshare_submit),
        )
        .route(
            "/app/photos",
            get(web_apps::photos_page).post(web_apps::album_create_submit),
        )
        // GET mở lại trang ảnh (danh sách album nằm ở đó) thay vì 405.
        .route(
            "/app/photos/albums",
            get(web_apps::photos_page).post(web_apps::album_create_submit),
        )
        .route("/app/photos/albums/{id}", get(web_apps::album_detail_page))
        .route(
            "/app/photos/albums/{id}/rename",
            post(web_apps::album_rename_submit),
        )
        .route(
            "/app/photos/albums/{id}/trash",
            post(web_apps::album_trash_submit),
        )
        .route(
            "/app/photos/albums/{id}/restore",
            post(web_apps::album_restore_submit),
        )
        .route(
            "/app/photos/albums/{id}/photo",
            post(web_apps::album_photo_submit),
        )
        .route(
            "/app/photos/albums/{id}/share",
            post(web_apps::album_share_submit),
        )
        .route(
            "/app/photos/albums/{id}/unshare",
            post(web_apps::album_unshare_submit),
        )
        // G9 — link chia sẻ công khai (không cần đăng nhập).
        .route("/n/{token}", get(web_apps::note_share_page))
        .route("/e/{token}", get(web_apps::event_share_page))
        .route("/a/{token}", get(web_apps::album_share_page))
        .route(
            "/f/photo/{token}/{id}/thumb",
            get(api_apps::shared_photo_thumb),
        )
        .route("/f/photo/{token}/{id}/raw", get(api_apps::shared_photo_raw))
        .nest_service(
            "/static",
            // G10: ETag + Cache-Control và 304 cho tài nguyên tĩnh.
            axum::middleware::from_fn(crate::cache::static_etag).layer(ServeDir::new("static")),
        )
        .fallback(not_found)
        // G11: chống CSRF cho thao tác ghi của trình duyệt (mọi route).
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            csrf::csrf_guard,
        ))
        // G12: chốt ngôn ngữ request (user > cookie > Accept-Language) —
        // đặt task-local trước khi handler render template.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            lang_middleware,
        ))
        // G11: rate limit phân tầng theo IP / người dùng, chạy trước CSRF
        // để hết trần không tốn truy vấn DB.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            rate_limit_tier,
        ))
        .layer(
            // G11: log request có cấu trúc — method/path/remote trong span,
            // status/dur_ms khi trả; tự thành JSON khi ZB_LOG_FORMAT=json.
            TraceLayer::new_for_http()
                .make_span_with(|req: &axum::extract::Request| {
                    tracing::info_span!(
                        "http",
                        method = %req.method(),
                        path = %req.uri().path(),
                        remote = req
                            .extensions()
                            .get::<ConnectInfo<SocketAddr>>()
                            .map(|c| c.0.ip().to_string()),
                    )
                })
                .on_response(|res: &Response, dur: Duration, _span: &tracing::Span| {
                    tracing::info!(status = %res.status(), dur_ms = dur.as_millis() as u64, "request");
                }),
        )
        // G11: header bảo mật + CSP chặt, kèm đếm metric — mọi phản hồi.
        .layer(axum::middleware::from_fn(security_headers_with_metrics))
        .with_state(state)
}

/// Toàn bộ REST `/api/v1`: tách riêng để phủ guard API token của G8.
///
/// Mọi request mang `Authorization: Bearer` được xác thực bằng API token
/// (scope đọc / ghi); phiên cookie vẫn dùng được như cũ. Token hợp lệ được
/// đính vào request để `CurrentUser` dùng lại — phân quyền đi qua một tầng.
fn api_routes(state: AppState) -> Router<AppState> {
    Router::new()
        // G6 — bình luận, dòng thời gian, thông báo.
        .route(
            "/api/v1/tables/{table_id}/records/{record_id}/comments",
            get(api::list_record_comments).post(api::create_record_comment),
        )
        .route(
            "/api/v1/tables/{table_id}/records/{record_id}/activity",
            get(api::list_record_activity),
        )
        .route(
            "/api/v1/files/{file_id}/comments",
            get(api::list_file_comments).post(api::create_file_comment),
        )
        .route(
            "/api/v1/files/{file_id}/activity",
            get(api::list_file_activity),
        )
        .route("/api/v1/comments/{comment_id}", delete(api::delete_comment))
        .route("/api/v1/notifications", get(api::list_notifications))
        .route("/api/v1/notifications/read", post(api::read_notifications))
        // G3 — base / bảng / trường / bản ghi.
        .route("/api/v1/bases", get(api::list_bases).post(api::create_base))
        .route(
            "/api/v1/bases/{base_id}/tables",
            get(api::list_tables).post(api::create_table),
        )
        .route("/api/v1/bases/{base_id}", get(api::get_base))
        .route(
            "/api/v1/tables/{table_id}",
            get(api::list_fields)
                .delete(api::drop_table)
                .patch(api::rename_table),
        )
        .route(
            "/api/v1/tables/{table_id}/fields",
            get(api::list_fields).post(api::add_field),
        )
        .route(
            "/api/v1/tables/{table_id}/fields/{field_id}",
            delete(api::remove_field),
        )
        .route(
            "/api/v1/tables/{table_id}/records",
            get(api::list_records_api).post(api::create_record),
        )
        .route(
            "/api/v1/tables/{table_id}/records/batch",
            post(api::create_records_batch),
        )
        // G17 — xoá nhiều bản ghi (qua phê duyệt khi vượt ngưỡng).
        .route(
            "/api/v1/tables/{table_id}/records/bulk-trash",
            post(api::bulk_trash_records),
        )
        .route(
            "/api/v1/tables/{table_id}/records/{record_id}",
            get(api::get_record_api)
                .put(api::update_record)
                .delete(api::trash_record),
        )
        .route(
            "/api/v1/tables/{table_id}/records/{record_id}/restore",
            post(api::restore_record),
        )
        .route(
            "/api/v1/tables/{table_id}/records/{record_id}/purge",
            post(api::purge_record),
        )
        .route(
            "/api/v1/tables/{table_id}/prefs",
            get(api::get_prefs).put(api::put_prefs),
        )
        .route(
            "/api/v1/tables/{table_id}/recompute",
            post(api::recompute_table),
        )
        // G4 — dạng xem: CRUD, chia sẻ, khóa, bản ghi theo view.
        .route(
            "/api/v1/tables/{table_id}/views",
            get(api::list_views_api).post(api::create_view_api),
        )
        .route(
            "/api/v1/views/{view_id}",
            get(api::get_view_api)
                .patch(api::patch_view_api)
                .delete(api::delete_view_api),
        )
        .route(
            "/api/v1/views/{view_id}/share",
            post(api::share_view_api).delete(api::unshare_view_api),
        )
        .route("/api/v1/views/{view_id}/lock", post(api::lock_view_api))
        .route(
            "/api/v1/views/{view_id}/records",
            get(api::view_records_api),
        )
        // G5 — API tệp / thư mục / upload chia khối / chia sẻ / quota.
        .merge(api_files::router())
        // G13 — API E2EE: thiết bị, khoá, không gian riêng tư.
        .merge(api_e2ee::router())
        // G14 — API chat: thiết bị công khai thành viên phòng (bọc DEK).
        .merge(api_chat::router())
        // G8 — API token cá nhân.
        .route(
            "/api/v1/tokens",
            get(api_tokens::list_api).post(api_tokens::create_api),
        )
        .route("/api/v1/tokens/{id}", delete(api_tokens::revoke_api))
        // G8 — webhook, import, export.
        .merge(webhooks::router())
        .merge(imports::router())
        .merge(export::router())
        // G17 — rule tự động hoá + phê duyệt.
        .merge(automation::router())
        .merge(approvals::router())
        // G18 — quản trị federation (peer, share, nhận mời).
        .merge(federation::api_router())
        // G9 — Notes / Calendar / Photos.
        .merge(api_apps::router())
        // G10 — tìm kiếm toàn cục: bản ghi, tệp, ghi chú, sự kiện.
        .merge(search::router())
        // G19 — REST quản trị hệ plugin.
        .merge(plugins::router())
        .route_layer(axum::middleware::from_fn_with_state(state, api_token_guard))
}

/// Guard API token cho /api/v1: xác thực Bearer một lần, chặn token chỉ-đọc
/// với mọi phương thức ghi, và đính user đã giải vào request extensions.
/// Middleware rate limit phân tầng (G11): API theo IP + phiên; thao tác ghi
/// trên web theo IP + phiên. GET trang thường không giới hạn (đọc rẻ).
async fn rate_limit_tier(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_owned();
    let is_unsafe = matches!(
        req.method(),
        &axum::http::Method::POST
            | &axum::http::Method::PUT
            | &axum::http::Method::PATCH
            | &axum::http::Method::DELETE
    );
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    // Bí mật định danh người dùng: Bearer token, không thì cookie phiên —
    // hash làm khoá để không lưu giá trị bí mật trong bộ nhớ limiter.
    let identity = auth::bearer_token(req.headers())
        .or_else(|| auth::cookie_token(req.headers(), auth::SESSION_COOKIE));
    let window = Duration::from_secs(60);
    // Link chia sẻ công khai (/f/...) là mặt phẳng brute-force: đo mật khẩu
    // share không qua đăng nhập nên cần trần riêng, chặt hơn API.
    if path.starts_with("/f/") {
        const SHARE_PER_MIN: usize = 30;
        if let Some(ip) = ip {
            if !state
                .rate_limiter
                .check(&ratelimit::action_key(ip, "share"), SHARE_PER_MIN, window)
            {
                return too_many_requests(&path);
            }
        }
        return next.run(req).await;
    }
    let (action, per_min) = if path.starts_with("/api/") || path.starts_with("/fed/") {
        ("api", state.config.rate_api_per_min as usize)
    } else if path.starts_with("/app/") && is_unsafe {
        ("web", state.config.rate_web_per_min as usize)
    } else {
        return next.run(req).await;
    };
    if let Some(ip) = ip {
        if !state
            .rate_limiter
            .check(&ratelimit::action_key(ip, action), per_min, window)
        {
            return too_many_requests(&path);
        }
    }
    if let Some(identity) = identity {
        if !state
            .rate_limiter
            .check(&ratelimit::user_key(&identity, action), per_min, window)
        {
            return too_many_requests(&path);
        }
    }
    next.run(req).await
}

/// Phản hồi 429 kèm Retry-After theo định dạng của đường dẫn.
fn too_many_requests(path: &str) -> Response {
    if path.starts_with("/api/") {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, "60")],
            axum::Json(serde_json::json!({
                "error": "quá nhiều yêu cầu — thử lại sau một phút"
            })),
        )
            .into_response();
    }
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(RETRY_AFTER, "60")],
        "Quá nhiều yêu cầu — thử lại sau một phút.",
    )
        .into_response()
}

async fn api_token_guard(
    State(state): State<AppState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::Method;
    if let Some(token) = auth::bearer_token(req.headers()) {
        match auth::resolve_api_token(&state.pool, &token).await {
            Ok(Some(resolved)) => {
                // G19: token là chứng cứ phía máy chủ (token người dùng lẫn token
                // plugin) nên không được chạm nội dung E2EE — khoá, DEK bọc,
                // bản sao lưu, tệp riêng tư, trao đổi khoá phòng chat. Nội dung
                // E2EE chỉ đi qua phiên trình duyệt, nơi khoá chỉ sống trong client.
                let path = req.uri().path();
                let e2ee = path.starts_with("/api/v1/e2ee")
                    || (path.starts_with("/api/v1/chat/rooms/") && path.ends_with("/devices"));
                if e2ee {
                    let _ = auth::audit(
                        &state.pool,
                        Some(resolved.user.id),
                        "e2ee.token_denied",
                        path,
                        json!({ "reason": "e2ee chỉ truy cập qua phiên trình duyệt" }),
                        None,
                    )
                    .await;
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({
                            "error": "nội dung E2EE chỉ truy cập qua phiên trình duyệt, không qua API token"
                        })),
                    )
                        .into_response();
                }
                let write = resolved.scopes.iter().any(|s| s == "write");
                if !write && !matches!(*req.method(), Method::GET | Method::HEAD) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "error": "token chỉ có phạm vi đọc" })),
                    )
                        .into_response();
                }
                req.extensions_mut().insert(resolved);
            }
            Ok(None) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "API token không hợp lệ, đã thu hồi hoặc hết hạn" })),
                )
                    .into_response();
            }
            Err(err) => {
                tracing::error!(?err, "lỗi tra cứu API token");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "lỗi tra cứu token" })),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

// ---------- G12: i18n middleware ----------

/// Chốt ngôn ngữ cho request: preference người dùng > cookie `zb_lang` >
/// Accept-Language. Gán task-local để mọi tầng phía dưới (handler, template,
/// thông báo lỗi) đọc cùng một giá trị; đồng thời gắn lại cookie cho trình
/// duyệt ghi nhớ khi nguồn chỉ là Accept-Language.
async fn lang_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let headers = req.headers().clone();
    let cookie = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| {
            c.split(';')
                .find_map(|part| part.strip_prefix("zb_lang=").map(|v| v.trim().to_owned()))
        });
    let accept = headers
        .get(axum::http::header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned());

    // Tài nguyên không render văn bản (tĩnh, health, metrics, favicon) không
    // cần preference theo phiên — bỏ hẳn truy vấn DB mỗi request (audit 3-L4).
    let no_db_path = {
        let p = req.uri().path();
        p.starts_with("/static/")
            || p.starts_with("/health")
            || p.starts_with("/metrics")
            || p == "/favicon.ico"
            || p.starts_with("/.well-known/")
    };
    let preferred = if no_db_path {
        None
    } else {
        auth::session_user(&state.pool, &headers, &state.config)
            .await
            .ok()
            .flatten()
            .and_then(|u| u.locale)
    };

    let lang = i18n::resolve(preferred.as_deref(), cookie.as_deref(), accept.as_deref());

    let mut res = i18n::set_for_request(lang, next.run(req)).await;
    // Ghi nhớ ngôn ngữ suy ra từ Accept-Language để các request sau khỏi đoán lại.
    if cookie.is_none() && !matches!(lang, i18n::Lang::Vi) {
        set_cookie(
            &mut res,
            &format!(
                "zb_lang={}; Path=/; Max-Age=31536000; SameSite=Lax",
                lang.code()
            ),
        );
    }
    res
}

// ---------- G12: chọn ngôn ngữ ----------

#[derive(Deserialize)]
struct LanguageForm {
    lang: String,
}

/// Lưu preference ngôn ngữ của người dùng vào users.locale; đồng thời đồng bộ
/// cookie để các trang công khai (đăng nhập, chia sẻ) cùng theo ngôn ngữ đó.
async fn set_language(
    State(state): State<AppState>,
    current: CurrentUser,
    Form(form): Form<LanguageForm>,
) -> Result<Response, AppError> {
    // V2-81: giá trị lạ trước đây nuốt về "vi" im lặng + không audit —
    // bất đối xứng với mọi thay đổi user khác. Báo 400 và luôn ghi audit.
    let Some(lang) = i18n::Lang::parse(&form.lang) else {
        return Ok((StatusCode::BAD_REQUEST, "mã ngôn ngữ không hợp lệ").into_response());
    };
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.language_set",
        &current.user.username,
        json!({ "lang": lang.code() }),
        None,
    )
    .await?;
    sqlx::query("update users set locale = $1, updated_at = now() where id = $2")
        .bind(lang.code())
        .bind(current.user.id)
        .execute(&state.pool)
        .await?;
    tracing::info!(user_id = %current.user.id, lang = lang.code(), "auth.language_set");

    let mut res = Redirect::to("/app/account").into_response();
    set_cookie(
        &mut res,
        &format!(
            "zb_lang={}; Path=/; Max-Age=31536000; SameSite=Lax",
            lang.code()
        ),
    );
    Ok(res)
}

/// Gộp hai middleware nhẹ của G11: metric đếm request và header bảo mật —
/// một lần duyệt response thay vì hai.
async fn security_headers_with_metrics(req: Request, next: Next) -> Response {
    let res = metrics::track_request(req, next).await;
    security::security_headers_response(res)
}

/// Healthcheck sâu (G11): DB trả lời, migration mới nhất đã áp, storage đọc
/// ghi được. Dùng cho liveness/readiness của orchestrator và sau nâng cấp.
// 3.6: probe storage đắt (S3: PUT+GET tính tiền) và path công khai không
// rate limit — cache kết quả 30 giây, kèm rate limit 12 req/phút cho chính
// endpoint này trước khi chạm storage.
static HEALTH_CACHE: std::sync::LazyLock<tokio::sync::Mutex<Option<(std::time::Instant, bool)>>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(None));
async fn health_ready(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "health_ready"),
        12,
        std::time::Duration::from_secs(60),
    ) {
        return (StatusCode::TOO_MANY_REQUESTS, "too many health probes").into_response();
    }
    // 3.6: dùng cache trong 30 giây thay vì quét storage mỗi lần gọi.
    if let Some((at, ready)) = *HEALTH_CACHE.lock().await {
        if at.elapsed() < std::time::Duration::from_secs(30) {
            return ready_status(ready);
        }
    }
    let db_ok = sqlx::query("select 1").execute(&state.pool).await.is_ok();
    let latest =
        sqlx::query_scalar::<_, i64>("select coalesce(max(version), -1) from _sqlx_migrations")
            .fetch_one(&state.pool)
            .await
            .unwrap_or(-1);
    let migrations = sqlx::migrate!();
    let expected = migrations.iter().map(|m| m.version).max().unwrap_or(-1);
    let migrations_ok = latest == expected;
    // Thăm dò storage: ghi rồi đọc lại 16 byte — phủ cả local và S3.
    let storage_ok = async {
        let key = "health/ready";
        if state
            .files
            .put(key, bytes::Bytes::from_static(b"zentbase-ready-probe"))
            .await
            .is_err()
        {
            return false;
        }
        state.files.get(key).await.is_ok()
    }
    .await;
    let ready = db_ok && migrations_ok && storage_ok;
    *HEALTH_CACHE.lock().await = Some((std::time::Instant::now(), ready));
    ready_status(ready)
}

/// Phản hồi chuẩn hoá cho health_ready (kể cả nhánh cache).
fn ready_status(ready: bool) -> Response {
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not-ready" },
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_secs": metrics::STARTED_AT.get().map(|t| t.elapsed().as_secs()).unwrap_or(0),
        })),
    )
        .into_response()
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let db_ok = sqlx::query("SELECT 1").execute(&state.pool).await.is_ok();
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({ "status": if db_ok { "ok" } else { "degraded" }, "database": db_ok })),
    )
}

/// G12: trang so sánh ngắn cho người mới — công khai, không đăng nhập.
async fn compare_page() -> impl IntoResponse {
    HtmlTemplate(CompareTemplate)
}

/// Trang chủ: đã đăng nhập thì vào ứng dụng, chưa thì sang trang đăng nhập.
async fn root(State(state): State<AppState>, headers: HeaderMap) -> Redirect {
    let logged_in = auth::session_user(&state.pool, &headers, &state.config)
        .await
        .map(|found| found.is_some())
        .unwrap_or(false);
    if logged_in {
        Redirect::to("/app")
    } else {
        Redirect::to("/login")
    }
}

async fn login_page(
    Query(q): Query<LoginErrQuery>,
) -> impl IntoResponse {
    // Link sâu kiểu /login?err=... phải hiện thông báo thay vì trang đăng nhập
    // im lặng; POST sai mật khẩu thì vẫn render lỗi trực tiếp qua login_error().
    let error = if q.err.as_deref().unwrap_or("").trim().is_empty() {
        String::new()
    } else {
        "Đăng nhập không thành công — kiểm tra lại tên đăng nhập hoặc mật khẩu.".to_owned()
    };
    HtmlTemplate(LoginTemplate { error })
}

#[derive(Deserialize)]
struct LoginErrQuery {
    err: Option<String>,
}

#[derive(Deserialize)]
struct LoginForm {
    identifier: String,
    password: String,
}

async fn login_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "login"),
        LOGIN_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            None,
            "auth.login_limited",
            "",
            json!({}),
            ip.as_deref(),
        )
        .await?;
        return Ok(status_page(
            StatusCode::TOO_MANY_REQUESTS,
            LoginTemplate {
                error: i18n::tr("Quá nhiều lần thử. Hãy đợi vài phút rồi đăng nhập lại."),
            },
        ));
    }

    let identifier = form.identifier.trim().to_owned();
    let found = sqlx::query_as::<_, auth::LoginUserRow>(
        "select id, username, password_hash from users where (username = $1 or email = $1) and is_active",
    )
    .bind(&identifier)
    .fetch_optional(&state.pool)
    .await?;

    let Some(user) = found else {
        // Không tồn tại tài khoản: vẫn chạy một lần Argon2 để thời gian phản hồi như thường.
        auth::dummy_verify(&form.password);
        auth::audit(
            &state.pool,
            None,
            "auth.login_failed",
            &identifier,
            json!({ "reason": "unknown_account" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(login_error(&i18n::tr("Thông tin đăng nhập không đúng.")));
    };

    if !auth::verify_password(&form.password, &user.password_hash) {
        auth::audit(
            &state.pool,
            Some(user.id),
            "auth.login_failed",
            &user.username,
            json!({ "reason": "wrong_password" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(login_error(&i18n::tr("Thông tin đăng nhập không đúng.")));
    }

    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let token = auth::create_session(
        &state.pool,
        user.id,
        &agent,
        ip.as_deref(),
        state.config.session_ttl_secs,
    )
    .await?;
    auth::audit(
        &state.pool,
        Some(user.id),
        "auth.login",
        &user.username,
        json!({}),
        ip.as_deref(),
    )
    .await?;
    sqlx::query("update users set last_login_at = now() where id = $1")
        .bind(user.id)
        .execute(&state.pool)
        .await?;

    let mut res = Redirect::to("/app").into_response();
    set_cookie(&mut res, &auth::session_cookie(&token, &state.config));
    Ok(res)
}

fn login_error(message: &str) -> Response {
    HtmlTemplate(LoginTemplate {
        error: message.to_owned(),
    })
    .into_response()
}

async fn register_page() -> impl IntoResponse {
    HtmlTemplate(RegisterTemplate {
        error: String::new(),
        username: String::new(),
        email: String::new(),
    })
}

#[derive(Deserialize)]
struct RegisterForm {
    username: String,
    email: String,
    password: String,
}

async fn register_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "register"),
        REGISTER_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            None,
            "auth.register_limited",
            "",
            json!({}),
            ip.as_deref(),
        )
        .await?;
        return Ok(status_page(
            StatusCode::TOO_MANY_REQUESTS,
            RegisterTemplate {
                error: i18n::tr("Quá nhiều lần thử. Hãy đợi vài phút rồi đăng ký lại."),
                username: String::new(),
                email: String::new(),
            },
        ));
    }

    let username = form.username.trim().to_owned();
    let email = form.email.trim().to_owned();
    let redisplay = |msg: String| {
        HtmlTemplate(RegisterTemplate {
            error: msg,
            username: username.clone(),
            email: email.clone(),
        })
        .into_response()
    };

    if let Err(msg) = auth::valid_username(&username) {
        return Ok(redisplay(msg.to_owned()));
    }
    if let Err(msg) = auth::valid_email(&email) {
        return Ok(redisplay(msg.to_owned()));
    }
    if let Err(msg) = auth::valid_password(&form.password) {
        return Ok(redisplay(msg.to_owned()));
    }

    // Thông báo thân thiện trước; unique index trong DB vẫn là rào cản cuối cùng.
    if username_taken(&state.pool, &username).await? {
        return Ok(redisplay(i18n::tr("Tên người dùng đã được sử dụng.")));
    }
    if email_taken(&state.pool, &email).await? {
        return Ok(redisplay(i18n::tr("Email đã được sử dụng.")));
    }

    let hash = auth::hash_password(&form.password)?;
    // Người đăng ký đầu tiên nhận vai owner. Khi hai đăng ký đầu tiên đến
    // cùng lúc, index duy nhất users_single_bootstrap_admin (migration 0019)
    // quyết định bên nào thắng; bên thua tạo tài khoản với vai mặc định.
    let mut is_first = count_users(&state.pool).await? == 0;
    let user_id: uuid::Uuid = loop {
        match sqlx::query_scalar(
            "insert into users (username, email, password_hash, is_bootstrap_admin)
             values ($1, $2, $3, $4) returning id",
        )
        .bind(&username)
        .bind(&email)
        .bind(&hash)
        .bind(is_first)
        .fetch_one(&state.pool)
        .await
        {
            Ok(id) => break id,
            Err(e) => match unique_violation(&e) {
                Some(constraint) if is_first && constraint == "users_single_bootstrap_admin" => {
                    is_first = false;
                }
                // Ai đó vừa lấy tên hoặc email này: báo như kiểm tra phía trên.
                Some(_) => {
                    return Ok(redisplay(i18n::tr(
                        "Tên người dùng hoặc email đã được sử dụng.",
                    )))
                }
                None => return Err(e.into()),
            },
        }
    };
    let role_key = if is_first {
        ROLE_OWNER
    } else {
        state.config.default_role.as_str()
    };
    assign_role(&state.pool, user_id, role_key).await?;
    auth::audit(
        &state.pool,
        Some(user_id),
        "auth.register",
        &username,
        json!({ "first_user": is_first, "role": role_key }),
        ip.as_deref(),
    )
    .await?;

    // Đăng ký xong vào thẳng ứng dụng.
    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let token = auth::create_session(
        &state.pool,
        user_id,
        &agent,
        ip.as_deref(),
        state.config.session_ttl_secs,
    )
    .await?;
    let mut res = Redirect::to("/app").into_response();
    set_cookie(&mut res, &auth::session_cookie(&token, &state.config));
    Ok(res)
}

async fn logout(
    State(state): State<AppState>,
    current: CurrentUser,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    auth::revoke_session(&state.pool, current.user.session_id).await?;
    // G11: huỷ cả cache CSRF của cookie này để token hết tác dụng ngay.
    if let Some(token) = auth::cookie_token(&headers, auth::SESSION_COOKIE) {
        state
            .meta
            .invalidate_session_guard(&auth::token_hash(&token));
    }
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.logout",
        &current.user.username,
        json!({}),
        None,
    )
    .await?;
    let mut res = Redirect::to("/login").into_response();
    set_cookie(&mut res, &auth::clear_session_cookie(&state.config));
    Ok(res)
}

async fn logout_all(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let revoked = auth::revoke_all_sessions(&state.pool, current.user.id, None).await?;
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.logout_all",
        &current.user.username,
        json!({ "revoked": revoked }),
        None,
    )
    .await?;
    let mut res = Redirect::to("/login").into_response();
    set_cookie(&mut res, &auth::clear_session_cookie(&state.config));
    Ok(res)
}

/// G11 — thu hồi một phiên đăng nhập từ danh sách thiết bị trên trang tài
/// khoản; chỉ cho phiên của chính người đó.
async fn session_revoke_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let revoked = auth::revoke_session_of(&state.pool, id, current.user.id).await?;
    // V2-80: trước đây báo thành công cả khi không thuộc mình / không tồn
    // tại (revoked=false) — người dùng tưởng phiên lạ đã bị thu hồi.
    if revoked {
        auth::audit(
            &state.pool,
            Some(current.user.id),
            "auth.session_revoked",
            &current.user.username,
            json!({ "session_id": id }),
            None,
        )
        .await?;
        Ok(Redirect::to("/app/account?ok=session_revoked").into_response())
    } else {
        Ok(Redirect::to("/app/account?err=session_not_found").into_response())
    }
}

async fn dashboard(current: CurrentUser) -> Result<impl IntoResponse, AppError> {
    Ok(HtmlTemplate(DashboardTemplate {
        user: user_view(&current),
    }))
}

#[derive(Deserialize)]
struct AccountQuery {
    ok: Option<String>,
    err: Option<String>,
}

async fn account(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<AccountQuery>,
) -> Result<impl IntoResponse, AppError> {
    let mut page = account_page_with_token(&state, &current, String::new()).await?;
    page.ok = q.ok.unwrap_or_default();
    page.err = q.err.unwrap_or_default();
    Ok(HtmlTemplate(page).into_response())
}

/// Dựng toàn bộ trang tài khoản: phiên + token API; `token` là token vừa tạo
/// để hiển thị đúng một lần (rỗng khi render bình thường).
pub async fn account_page_with_token(
    state: &AppState,
    current: &CurrentUser,
    token: String,
) -> Result<AccountTemplate, AppError> {
    // host(ip) trả về text để không cần feature ipnet; id đổi tên là ip_output tránh đè cột ip.
    let rows = sqlx::query_as::<_, SessionListRow>(
        "select id, host(ip) as ip_host, user_agent, created_at, expires_at, last_seen_at
         from sessions
         where user_id = $1 and revoked_at is null and expires_at > now()
         order by last_seen_at desc",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;

    let sessions = rows
        .into_iter()
        .map(|r| SessionView {
            current: r.id == current.user.session_id,
            ip: r.ip_host.unwrap_or_default(),
            agent: truncate(&r.user_agent, 60),
            device: device_label(&r.user_agent),
            last_seen: fmt_time(r.last_seen_at),
            created: fmt_time(r.created_at),
            expires: fmt_time(r.expires_at),
            sid: r.id.to_string(),
        })
        .collect();

    // G8: token API của chính người dùng.
    let tokens = api_tokens::list_tokens(&state.pool, current.user.id)
        .await?
        .into_iter()
        .map(|t| {
            let write = t
                .scopes
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "write"));
            TokenView {
                id: t.id.to_string(),
                name: t.name,
                prefix: t.prefix,
                scope_label: if write {
                    i18n::tr("đọc + ghi")
                } else {
                    i18n::tr("chỉ đọc")
                },
                created: fmt_time(t.created_at),
                last_used: t.last_used_at.map(fmt_time).unwrap_or_else(|| "—".into()),
                expires: t
                    .expires_at
                    .map(fmt_time)
                    .unwrap_or_else(|| i18n::tr("không hết hạn")),
                expiring: t
                    .expires_at
                    .is_some_and(|e| e - chrono::Utc::now() < chrono::Duration::days(7)),
            }
        })
        .collect();

    Ok(AccountTemplate {
        user: user_view(current),
        sessions,
        tokens,
        new_token: token,
        ok: String::new(),
        err: String::new(),
    })
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
    confirm_password: String,
}

/// Đổi mật khẩu: xác minh mật khẩu hiện tại, thu hồi mọi phiên khác sau khi đổi.
async fn change_password(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    current: CurrentUser,
    Form(form): Form<PasswordForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    // Đổi mật khẩu là cánh cửa nhạy cảm: giới hạn số lần thử như đăng nhập.
    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "password"),
        LOGIN_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            Some(current.user.id),
            "auth.login_limited",
            "",
            json!({ "via": "password" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(Redirect::to("/app/account?err=limited").into_response());
    }

    let stored: Option<String> =
        sqlx::query_scalar("select password_hash from users where id = $1")
            .bind(current.user.id)
            .fetch_one(&state.pool)
            .await
            .ok();
    if !stored
        .as_deref()
        .map(|h| auth::verify_password(&form.current_password, h))
        .unwrap_or(false)
    {
        auth::audit(
            &state.pool,
            Some(current.user.id),
            "auth.password_change_failed",
            &current.user.username,
            json!({ "reason": "wrong_current" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(Redirect::to("/app/account?err=wrong_current").into_response());
    }
    if auth::valid_password(&form.new_password).is_err() {
        return Ok(Redirect::to("/app/account?err=weak").into_response());
    }
    if form.new_password != form.confirm_password {
        return Ok(Redirect::to("/app/account?err=mismatch").into_response());
    }

    let new_hash = auth::hash_password(&form.new_password)?;
    sqlx::query("update users set password_hash = $2, updated_at = now() where id = $1")
        .bind(current.user.id)
        .bind(&new_hash)
        .execute(&state.pool)
        .await?;
    // Thu hồi toàn bộ phiên khác; phiên đang thực hiện đổi mật khẩu được giữ lại.
    auth::revoke_all_sessions(&state.pool, current.user.id, Some(current.user.session_id)).await?;
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.password_changed",
        &current.user.username,
        json!({}),
        ip.as_deref(),
    )
    .await?;
    Ok(Redirect::to("/app/account?ok=password_changed").into_response())
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate))
}

// ---------- G2: quản trị thành viên ----------

#[derive(Deserialize)]
struct MembersQuery {
    ok: Option<String>,
}

#[derive(Deserialize)]
struct InviteForm {
    email: String,
    role: String,
}

#[derive(Deserialize)]
struct RoleForm {
    user_id: String,
    role: String,
}

#[derive(Deserialize)]
struct UserIdForm {
    user_id: String,
}

#[derive(sqlx::FromRow)]
struct MemberRow {
    id: Uuid,
    username: String,
    email: String,
    display_name: String,
    is_active: bool,
    role_key: String,
    #[allow(dead_code)]
    role_name: String,
    last_login_at: Option<chrono::DateTime<chrono::Utc>>,
}

const MEMBERS_SQL: &str = "select u.id, u.username, u.email, u.display_name, u.is_active,
        coalesce(r.key, 'member') as role_key, coalesce(r.name, 'Thành viên') as role_name,
        u.last_login_at
 from users u
 left join lateral (
     select ro.key, ro.name
     from user_roles ur
     join roles ro on ro.id = ur.role_id
     where ur.user_id = u.id and ur.base_id is null
     order by case ro.key
         when 'owner' then 0 when 'admin' then 1 when 'member' then 2 else 3 end
     limit 1
 ) r on true
 where not u.is_service";

async fn members_page(
    State(state): State<AppState>,
    current: Access<ManageMembers>,
    Query(q): Query<MembersQuery>,
) -> Result<Response, AppError> {
    render_members(
        &state,
        &current.current,
        None,
        String::new(),
        String::new(),
        q.ok.unwrap_or_default(),
    )
    .await
}

async fn render_members(
    state: &AppState,
    current: &CurrentUser,
    invite_link: Option<String>,
    invite_email: String,
    error: String,
    ok: String,
) -> Result<Response, AppError> {
    let rows = sqlx::query_as::<_, MemberRow>(MEMBERS_SQL)
        .fetch_all(&state.pool)
        .await?;
    let members = rows
        .into_iter()
        .map(|r| {
            let name_for_strong = if r.display_name.trim().is_empty() {
                r.username.clone()
            } else {
                r.display_name.clone()
            };
            MemberView {
                id: r.id.to_string(),
                username: r.username,
                display_name: name_for_strong,
                email: r.email,
                is_owner: r.role_key == ROLE_OWNER,
                role_key: r.role_key,
                role_name: r.role_name,
                is_active: r.is_active,
                last_login: fmt_time_opt(r.last_login_at),
            }
        })
        .collect();
    Ok(HtmlTemplate(MembersTemplate {
        user: user_view(current),
        members,
        invite_link,
        invite_email,
        invite_ttl_hours: (state.config.invite_ttl_secs / 3600) as i64,
        error,
        ok,
    })
    .into_response())
}

async fn invite_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    current: Access<ManageMembers>,
    Form(form): Form<InviteForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    let actor_role = actor_role(&current.current);
    let email = form.email.trim().to_owned();

    let redisplay = |error: String| {
        render_members(
            &state,
            &current.current,
            None,
            String::new(),
            error,
            String::new(),
        )
    };

    if let Err(msg) = auth::valid_email(&email) {
        return redisplay(msg.to_owned()).await;
    }
    // Vai mời phải là vai hệ thống: vai nội bộ như plugin:* không được trao
    // qua lời mời — người nhận sẽ thừa hưởng nguyên bộ quyền của vai đó.
    if !authz::is_system_role(form.role.trim()) {
        return redisplay(i18n::tr("Vai không hợp lệ.")).await;
    }
    let Some(role_id) = role_id_by_key(&state.pool, form.role.trim()).await? else {
        return redisplay(i18n::tr("Vai không hợp lệ.")).await;
    };
    // Chỉ owner được tạo lời mời với vai owner — chặn ở cả handler, không chỉ ở UI.
    if form.role.trim() == ROLE_OWNER && actor_role != ROLE_OWNER {
        let res = authz::deny(
            &state.pool,
            Some(current.current.user.id),
            authz::MEMBER_INVITE,
            "/app/admin/members",
            &DenyReason::OwnerGrantRequired,
            ip.as_deref(),
        )
        .await;
        return Ok(res);
    }

    let token = auth::new_session_token();
    let invite_id: Uuid = sqlx::query_scalar(
        "insert into invite_tokens (token_hash, email, role_id, created_by, expires_at)
         values ($1, $2, $3, $4, now() + make_interval(secs => $5))
         returning id",
    )
    .bind(auth::token_hash(&token))
    .bind(&email)
    .bind(role_id)
    .bind(current.current.user.id)
    .bind(state.config.invite_ttl_secs as i32)
    .fetch_one(&state.pool)
    .await?;
    auth::audit(
        &state.pool,
        Some(current.current.user.id),
        "member.invite",
        &email,
        json!({ "role": form.role, "invite_id": invite_id }),
        ip.as_deref(),
    )
    .await?;

    render_members(
        &state,
        &current.current,
        Some(format!("/invite/{token}")),
        email,
        String::new(),
        String::new(),
    )
    .await
}

async fn role_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    current: Access<ManageMembers>,
    Form(form): Form<RoleForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    let actor_role = actor_role(&current.current);

    let Ok(target_id) = Uuid::parse_str(form.user_id.trim()) else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    let Some(target) = fetch_member(&state.pool, target_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    // Chỉ vai hệ thống được gán bằng đổi vai; vai plugin:* là của tài khoản
    // dịch vụ và không thể gán tay cho người dùng.
    if !authz::is_system_role(form.role.trim()) {
        return Ok(Redirect::to("/app/admin/members").into_response());
    }
    let Some(new_role_id) = role_id_by_key(&state.pool, form.role.trim()).await? else {
        return Ok(Redirect::to("/app/admin/members").into_response());
    };
    // Không ai tự đổi vai của chính mình (kể cả admin đưa mình lên owner):
    // nếu không có người khác duyệt, bất biến "một owner duy nhất" vỡ ngay.
    let same_user = target_id == current.current.user.id;
    if let Err(reason) =
        authz::can_set_role(&actor_role, &target.role_key, form.role.trim(), same_user)
    {
        return Ok(authz::deny(
            &state.pool,
            Some(current.current.user.id),
            MEMBER_MANAGE,
            "/app/admin/members/role",
            &reason,
            ip.as_deref(),
        )
        .await);
    }

    // Một người dùng giữ đúng một vai toàn cục: thay thế trong cùng một transaction.
    let mut tx = state.pool.begin().await?;
    sqlx::query("delete from user_roles where user_id = $1 and base_id is null")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into user_roles (user_id, role_id) values ($1, $2)")
        .bind(target_id)
        .bind(new_role_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Vai đã đổi: huỷ cache quyền của người bị đổi để hiệu lực ngay (G10).
    state.meta.invalidate_permissions(target_id);

    auth::audit(
        &state.pool,
        Some(current.current.user.id),
        "member.role_changed",
        &target.username,
        json!({ "from": target.role_key, "to": form.role.trim() }),
        ip.as_deref(),
    )
    .await?;
    Ok(Redirect::to("/app/admin/members?ok=role_changed").into_response())
}

async fn activate_submit(
    State(state): State<AppState>,
    current: Access<ManageMembers>,
    Form(form): Form<UserIdForm>,
) -> Result<Response, AppError> {
    set_member_active(state, current, form, true).await
}

async fn deactivate_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    current: Access<ManageMembers>,
    Form(form): Form<UserIdForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    let actor_role = actor_role(&current.current);

    let Ok(target_id) = Uuid::parse_str(form.user_id.trim()) else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    let Some(target) = fetch_member(&state.pool, target_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    // Tự khoá tài khoản của chính mình phải đi qua trang tài khoản / admin
    // khác — tránh admin tự tắt mình rồi mất chìa khoá quản trị cuối cùng.
    if target_id == current.current.user.id {
        return Ok(authz::deny(
            &state.pool,
            Some(current.current.user.id),
            MEMBER_MANAGE,
            "/app/admin/members/deactivate",
            &DenyReason::SelfRoleChange,
            ip.as_deref(),
        )
        .await);
    }
    if let Err(reason) = authz::can_deactivate(&actor_role, &target.role_key) {
        return Ok(authz::deny(
            &state.pool,
            Some(current.current.user.id),
            MEMBER_MANAGE,
            "/app/admin/members/deactivate",
            &reason,
            ip.as_deref(),
        )
        .await);
    }

    // Vô hiệu hoá kéo theo thu hồi mọi phiên đăng running của người đó.
    sqlx::query("update users set is_active = false, updated_at = now() where id = $1")
        .bind(target_id)
        .execute(&state.pool)
        .await?;
    auth::revoke_all_sessions(&state.pool, target_id, None).await?;
    // V2-9: API token cũng phải chết cùng tài khoản — nếu không, chu kỳ
    // deactivate → activate hồi sinh tức thì mọi token cũ làm "cửa hậu sống
    // sót" chạy không cần phiên.
    let revoked_tokens = crate::api_tokens::revoke_all_for_user(&state.pool, target_id).await?;
    auth::audit(
        &state.pool,
        Some(current.current.user.id),
        "member.deactivated",
        &target.username,
        json!({ "user_id": target_id, "api_tokens_revoked": revoked_tokens }),
        ip.as_deref(),
    )
    .await?;
    Ok(Redirect::to("/app/admin/members?ok=deactivated").into_response())
}

async fn set_member_active(
    state: AppState,
    current: Access<ManageMembers>,
    form: UserIdForm,
    active: bool,
) -> Result<Response, AppError> {
    let Ok(target_id) = Uuid::parse_str(form.user_id.trim()) else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    let Some(target) = fetch_member(&state.pool, target_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    sqlx::query("update users set is_active = $2, updated_at = now() where id = $1")
        .bind(target_id)
        .bind(active)
        .execute(&state.pool)
        .await?;
    auth::audit(
        &state.pool,
        Some(current.current.user.id),
        if active {
            "member.activated"
        } else {
            "member.deactivated"
        },
        &target.username,
        json!({ "user_id": target_id }),
        None,
    )
    .await?;
    let ok = if active { "activated" } else { "deactivated" };
    Ok(Redirect::to(&format!("/app/admin/members?ok={ok}")).into_response())
}

// ---------- G2: nhật ký kiểm tra ----------

#[derive(Deserialize)]
struct AuditQuery {
    user: Option<String>,
    action: Option<String>,
    before: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct AuditRow {
    id: i64,
    action: String,
    target: String,
    detail: serde_json::Value,
    ip_host: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
    actor: Option<String>,
}

async fn audit_page(
    State(state): State<AppState>,
    current: Access<ReadAudit>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AppError> {
    let (user_filter, filter_user) = match q.user.as_deref() {
        Some(u) if u != "all" => match Uuid::parse_str(u) {
            Ok(id) => (Some(id), u.to_owned()),
            Err(_) => (None, "all".to_owned()),
        },
        _ => (None, "all".to_owned()),
    };
    let (action_filter, filter_action) = match q.action.as_deref() {
        Some(a) if a != "all" => (Some(a.to_owned()), a.to_owned()),
        _ => (None, "all".to_owned()),
    };

    // Cursor theo id: nạp một dòng dư để biết còn "bản ghi cũ hơn" hay không.
    let rows = sqlx::query_as::<_, AuditRow>(
        "select a.id, a.action, a.target, a.detail, host(a.ip) as ip_host, a.created_at, u.username as actor
         from audit_log a
         left join users u on u.id = a.actor_id
         where ($1::uuid is null or a.actor_id = $1)
           and ($2::text is null or a.action = $2)
           and ($3::bigint is null or a.id < $3)
         order by a.id desc
         limit $4",
    )
    .bind(user_filter)
    .bind(action_filter)
    .bind(q.before)
    .bind(AUDIT_PAGE_SIZE + 1)
    .fetch_all(&state.pool)
    .await?;

    let next_cursor = if rows.len() as i64 > AUDIT_PAGE_SIZE {
        rows.last().map(|r| r.id)
    } else {
        None
    };
    let entries = rows
        .into_iter()
        .take(AUDIT_PAGE_SIZE as usize)
        .map(|r| {
            let label = authz::action_label(&r.action).to_owned();
            AuditView {
                time: fmt_time(r.created_at),
                actor: r.actor.unwrap_or_else(|| "—".into()),
                label,
                target: if r.target.is_empty() {
                    "—".into()
                } else {
                    r.target
                },
                ip: r.ip_host.unwrap_or_else(|| "—".into()),
                detail: compact_detail(&r.detail),
            }
        })
        .collect();

    let user_rows: Vec<(Uuid, String)> =
        sqlx::query_as("select id, username from users where not is_service order by username")
            .fetch_all(&state.pool)
            .await?;
    let users = user_rows
        .into_iter()
        .map(|(id, username)| UserOption {
            id: id.to_string(),
            username,
        })
        .collect();

    Ok(HtmlTemplate(AuditTemplate {
        user: user_view(&current.current),
        entries,
        users,
        actions: AUDIT_ACTIONS,
        filter_user,
        filter_action,
        next_cursor,
    })
    .into_response())
}

// ---------- G2: nhận lời mời ----------

#[derive(sqlx::FromRow)]
struct InviteRow {
    id: Uuid,
    email: String,
    role_id: Uuid,
    role_key: String,
    #[allow(dead_code)]
    role_name: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    used_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Deserialize)]
struct InviteRegisterForm {
    username: String,
    password: String,
}

/// Trạng thái lời mời: dùng được / đã dùng / đã hết hạn / không tồn tại.
enum InviteState {
    Valid(InviteRow),
    Used,
    Expired,
    Unknown,
}

async fn invite_state(pool: &sqlx::PgPool, token: &str) -> Result<InviteState, AppError> {
    let row = sqlx::query_as::<_, InviteRow>(
        "select i.id, i.email, i.role_id, r.key as role_key, r.name as role_name,
                i.expires_at, i.used_at
         from invite_tokens i
         join roles r on r.id = i.role_id
         where i.token_hash = $1",
    )
    .bind(auth::token_hash(token))
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(InviteState::Unknown);
    };
    if row.used_at.is_some() {
        return Ok(InviteState::Used);
    }
    if row.expires_at < chrono::Utc::now() {
        return Ok(InviteState::Expired);
    }
    Ok(InviteState::Valid(row))
}

fn invite_invalid(status: StatusCode) -> Response {
    let mut res = HtmlTemplate(InviteInvalidTemplate).into_response();
    *res.status_mut() = status;
    res
}

async fn invite_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let row = match invite_state(&state.pool, &token).await? {
        InviteState::Valid(row) => row,
        InviteState::Used => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Expired => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Unknown => return Ok(invite_invalid(StatusCode::NOT_FOUND)),
    };

    let current = auth::session_user(&state.pool, &headers, &state.config).await?;
    let logged_in = current.is_some();
    let csrf = current
        .as_ref()
        .map(|u| u.csrf_secret.clone())
        .unwrap_or_default();
    let email_mismatch = current
        .map(|u| !u.email.eq_ignore_ascii_case(&row.email))
        .unwrap_or(false);

    Ok(HtmlTemplate(InviteAcceptTemplate {
        token,
        csrf,
        invite_email: row.email,
        role_key: row.role_key,
        logged_in,
        email_mismatch,
        error: String::new(),
        username: String::new(),
    })
    .into_response())
}

async fn invite_register_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Form(form): Form<InviteRegisterForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    let redisplay = |row: InviteRow, error: String, username: String| {
        HtmlTemplate(InviteAcceptTemplate {
            token: token.clone(),
            csrf: String::new(),
            invite_email: row.email.clone(),
            role_key: row.role_key.clone(),
            logged_in: false,
            email_mismatch: false,
            error,
            username,
        })
        .into_response()
    };

    let row = match invite_state(&state.pool, &token).await? {
        InviteState::Valid(row) => row,
        InviteState::Used => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Expired => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Unknown => return Ok(invite_invalid(StatusCode::NOT_FOUND)),
    };

    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "invite"),
        REGISTER_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            None,
            "auth.register_limited",
            "",
            json!({ "via": "invite" }),
            ip.as_deref(),
        )
        .await?;
        let mut res = redisplay(
            row,
            "Quá nhiều lần thử. Hãy đợi vài phút rồi dùng lại đường link.".into(),
            String::new(),
        );
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return Ok(res);
    }

    let username = form.username.trim().to_owned();
    if let Err(msg) = auth::valid_username(&username) {
        return Ok(redisplay(row, msg.to_owned(), username));
    }
    if let Err(msg) = auth::valid_password(&form.password) {
        return Ok(redisplay(row, msg.to_owned(), username));
    }
    if username_taken(&state.pool, &username).await? {
        return Ok(redisplay(
            row,
            i18n::tr("Tên người dùng đã được sử dụng."),
            username,
        ));
    }
    // 3.4: email của lời mời trùng tài khoản đã có → 422 thân thiện, không
    // để unique index bắn 500 (register_submit đã check, đây là chỗ thiếu).
    if email_taken(&state.pool, &row.email).await? {
        return Ok(redisplay(row, i18n::tr("Email đã được sử dụng."), username));
    }

    let hash = auth::hash_password(&form.password)?;
    // Một transaction: chốt lời mời TRƯỚC khi tạo tài khoản — hai request
    // cùng dùng một link thì request thua bị rollback cả user lẫn role,
    // không còn "tài khoản mồ côi" có đủ quyền nhưng không liên kết mời.
    let mut tx = state.pool.begin().await?;
    let marked = sqlx::query(
        "update invite_tokens set used_at = now() where id = $1 and used_at is null returning id",
    )
    .bind(row.id)
    .fetch_optional(&mut *tx)
    .await?;
    if marked.is_none() {
        // Lời mời vừa bị dùng bởi một request khác — rollback toàn bộ.
        let _ = tx.rollback().await;
        return Ok(invite_invalid(StatusCode::GONE));
    }
    let user_id: Uuid = sqlx::query_scalar(
        "insert into users (username, email, password_hash, is_bootstrap_admin)
         values ($1, $2, $3, false) returning id",
    )
    .bind(&username)
    .bind(&row.email)
    .bind(&hash)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("insert into user_roles (user_id, role_id) values ($1, $2)")
        .bind(user_id)
        .bind(row.role_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("update invite_tokens set used_by = $2 where id = $1 and used_by is null")
        .bind(row.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let session = auth::create_session(
        &state.pool,
        user_id,
        &agent,
        ip.as_deref(),
        state.config.session_ttl_secs,
    )
    .await?;
    auth::audit(
        &state.pool,
        Some(user_id),
        "member.invite_accepted",
        &row.email,
        json!({ "role": row.role_key, "invite_id": row.id, "via": "register" }),
        ip.as_deref(),
    )
    .await?;

    let mut res = Redirect::to("/app").into_response();
    set_cookie(&mut res, &auth::session_cookie(&session, &state.config));
    Ok(res)
}

async fn invite_accept_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(token): Path<String>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    let actor_role = actor_role(&current);

    let row = match invite_state(&state.pool, &token).await? {
        InviteState::Valid(row) => row,
        InviteState::Used => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Expired => return Ok(invite_invalid(StatusCode::GONE)),
        InviteState::Unknown => return Ok(invite_invalid(StatusCode::NOT_FOUND)),
    };

    // Chỉ người dùng có đúng email được mời mới nhận được vai từ link này.
    if !current.user.email.eq_ignore_ascii_case(&row.email) {
        return Ok(authz::deny(
            &state.pool,
            Some(current.user.id),
            authz::MEMBER_INVITE,
            "/invite",
            &DenyReason::OwnerGrantRequired,
            ip.as_deref(),
        )
        .await);
    }
    // Owner giữ nguyên vai: một lời mời không thể giật vai chủ sở hữu.
    // same_user=false: vai do người tạo lời mời trao, không phải tự đổi vai.
    if let Err(reason) = authz::can_set_role(&actor_role, &actor_role, &row.role_key, false) {
        return Ok(authz::deny(
            &state.pool,
            Some(current.user.id),
            authz::MEMBER_INVITE,
            "/invite",
            &reason,
            ip.as_deref(),
        )
        .await);
    }

    let mut tx = state.pool.begin().await?;
    sqlx::query("delete from user_roles where user_id = $1 and base_id is null")
        .bind(current.user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into user_roles (user_id, role_id) values ($1, $2)")
        .bind(current.user.id)
        .bind(row.role_id)
        .execute(&mut *tx)
        .await?;
    let marked = sqlx::query(
        "update invite_tokens set used_at = now(), used_by = $2 where id = $1 and used_at is null",
    )
    .bind(row.id)
    .bind(current.user.id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if marked == 0 {
        return Ok(invite_invalid(StatusCode::GONE));
    }
    // Vai mới nhận từ lời mời: huỷ cache quyền để tính đúng từ request sau (G10).
    state.meta.invalidate_permissions(current.user.id);

    auth::audit(
        &state.pool,
        Some(current.user.id),
        "member.invite_accepted",
        &row.email,
        json!({ "role": row.role_key, "invite_id": row.id, "via": "login" }),
        ip.as_deref(),
    )
    .await?;
    Ok(Redirect::to("/app").into_response())
}

// ---------- G6: thông báo ----------

/// Trang thông báo: liệt kê 50 dòng mới nhất rồi đánh dấu tất cả đã đọc —
/// chuông trên shell hết số ngay khi người dùng mở trang này.
async fn notifications_page(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<impl IntoResponse, AppError> {
    let rows = comments::list_notifications(&state.pool, current.user.id, 50).await?;
    let items = rows
        .into_iter()
        .map(|n| NotificationItem {
            body: n.body,
            link: n.link,
            time: fmt_time(n.created_at),
            is_new: n.read_at.is_none(),
        })
        .collect();
    let unread = comments::unread_notifications(&state.pool, current.user.id).await?;
    // V2-52: GET không đổi trạng thái — mark_all_read chuyển hẳn sang
    // notifications_read_submit (POST); trước đây bấm link top-level (Lax
    // cho phép) là tẩy sạch thông báo chưa đọc của nạn nhân.
    Ok(HtmlTemplate(NotificationsTemplate {
        user: user_view(&current),
        items,
        unread,
    }))
}

async fn notifications_read_submit(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    comments::mark_all_read(&state.pool, current.user.id).await?;
    Ok(Redirect::to("/app/notifications").into_response())
}

/// Số thông báo chưa đọc cho chuông trên shell — fragment HTMX; ẩn khi = 0.
async fn notifications_badge(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<impl IntoResponse, AppError> {
    let unread = comments::unread_notifications(&state.pool, current.user.id).await?;
    Ok(HtmlTemplate(NotificationBadgeTemplate { unread }))
}

// ---------- trợ giúp ----------

/// Vai toàn cục hiện tại của người dùng; thiếu vai coi như member (không nên xảy ra).
fn actor_role(current: &CurrentUser) -> String {
    current
        .user
        .role_key
        .clone()
        .unwrap_or_else(|| "member".to_owned())
}

/// Lấy thông tin một thành viên theo id, dùng chung cho đổi vai và vô hiệu hoá.
const MEMBER_ONE_SQL: &str = "select u.id, u.username, u.email, u.display_name, u.is_active,
        coalesce(r.key, 'member') as role_key, coalesce(r.name, 'Thành viên') as role_name,
        u.last_login_at
 from users u
 -- 3.9: tài khoản service plugin-* không thuộc trang quản trị thành viên —
 -- admin không thể đổi vai/vô hiệu hoá chúng từ UI, phá provisioning G19.
 left join lateral (
     select ro.key, ro.name
     from user_roles ur
     join roles ro on ro.id = ur.role_id
     where ur.user_id = u.id and ur.base_id is null
     order by case ro.key
         when 'owner' then 0 when 'admin' then 1 when 'member' then 2 else 3 end
     limit 1
 ) r on true
 where u.id = $1 and not u.is_service";

async fn fetch_member(pool: &sqlx::PgPool, id: Uuid) -> Result<Option<MemberRow>, AppError> {
    let row = sqlx::query_as::<_, MemberRow>(MEMBER_ONE_SQL)
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// Chi tiết audit log hiển thị gọn: chuỗi JSON, cắt ở 60 ký tự.
fn compact_detail(v: &serde_json::Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

/// Định dạng thời gian; thiếu thời gian hiển thị gạch ngang.
fn fmt_time_opt(t: Option<chrono::DateTime<chrono::Utc>>) -> String {
    t.map(fmt_time).unwrap_or_else(|| "—".to_owned())
}

/// Tra cứu id vai theo key; trả None nếu key không tồn tại trong bảng roles.
async fn role_id_by_key(pool: &sqlx::PgPool, key: &str) -> Result<Option<Uuid>, AppError> {
    let row: Option<Uuid> = sqlx::query_scalar("select id from roles where key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// IP của client (có tính X-Forwarded-For chỉ khi kết nối từ proxy đáng tin).
fn client_ip(headers: &HeaderMap, addr: &SocketAddr) -> Option<String> {
    authz::client_ip_of(headers, Some(addr.ip()))
}

/// IP thật của client cho khoá rate-limit (2.2): X-Forwarded-For từ proxy
/// đáng tin, fallback socket peer — sau reverse proxy mọi request không còn
/// gộp chung một bucket.
pub(crate) fn real_ip(headers: &HeaderMap, addr: &SocketAddr) -> IpAddr {
    authz::client_ip_of(headers, Some(addr.ip()))
        .and_then(|s| s.parse::<IpAddr>().ok())
        .unwrap_or(addr.ip())
}

fn set_cookie(res: &mut Response, value: &str) {
    if let Ok(header) = HeaderValue::from_str(value) {
        res.headers_mut().append(SET_COOKIE, header);
    }
}

fn status_page<T: askama::Template>(status: StatusCode, template: T) -> Response {
    let mut res = HtmlTemplate(template).into_response();
    *res.status_mut() = status;
    res
}

pub(crate) fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u
            .role_name
            .clone()
            .unwrap_or_else(|| i18n::tr("Thành viên")),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".to_owned()),
        can_manage_members: current.can(authz::MEMBER_MANAGE),
        can_read_audit: current.can(authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn fmt_time(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%H:%M %d/%m/%Y UTC").to_string()
}

#[derive(sqlx::FromRow)]
struct SessionListRow {
    id: uuid::Uuid,
    ip_host: Option<String>,
    user_agent: String,
    created_at: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
    last_seen_at: chrono::DateTime<chrono::Utc>,
}

/// Tên thiết bị thân thiện từ User-Agent: "Chrome · Windows 11".
/// Best-effort — chuỗi lạ trả về nguyên bản đã cắt ngắn.
fn device_label(ua: &str) -> String {
    if ua.trim().is_empty() {
        return i18n::tr("Không rõ");
    }
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("OPR/") {
        "Opera"
    } else if ua.contains("Chrome/") {
        "Chrome"
    } else if ua.contains("Safari/") && ua.contains("Version/") {
        "Safari"
    } else if let Some(rest) = ua.split_once(' ').map(|(_, r)| r) {
        // client không phải trình duyệt: lấy token đầu làm tên (curl, script…)
        return format!("{} · {}", i18n::tr("Ứng dụng"), truncate(rest, 30));
    } else {
        // Trình duyệt lạ không nhận diện được tên.
        "Trình duyệt"
    };
    let os = if ua.contains("Windows NT 10") || ua.contains("Windows NT 11") {
        "Windows"
    } else if ua.contains("Windows") {
        "Windows (cũ)"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        "iOS"
    } else if ua.contains("Mac OS X") {
        "macOS"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        "Nền tảng khác"
    };
    format!("{} · {}", i18n::tr(browser), i18n::tr(os))
}

async fn count_users(pool: &sqlx::PgPool) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users")
        .fetch_one(pool)
        .await?;
    Ok(n)
}

/// Lỗi vi phạm ràng buộc duy nhất (SQLSTATE 23505) → tên constraint bị vi phạm.
fn unique_violation(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(db) if db.is_unique_violation() => db.constraint().map(str::to_owned),
        _ => None,
    }
}

async fn username_taken(pool: &sqlx::PgPool, username: &str) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users where username = $1")
        .bind(username)
        .fetch_one(pool)
        .await?;
    Ok(n > 0)
}

async fn email_taken(pool: &sqlx::PgPool, email: &str) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users where email = $1")
        .bind(email)
        .fetch_one(pool)
        .await?;
    Ok(n > 0)
}

async fn assign_role(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
    role_key: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into user_roles (user_id, role_id) select $1, r.id from roles r where r.key = $2",
    )
    .bind(user_id)
    .bind(role_key)
    .execute(pool)
    .await?;
    Ok(())
}
