//! G14 — trang web chat: danh sách phòng, phòng đang mở với lịch sử tin
//! nhắn, soạn / sửa / xoá tin, realtime qua SSE của hub G7 và tìm kiếm FTS.
//!
//! Trang render đầy đủ phía server nên đọc được khi JS tắt (phòng thường);
//! HTMX gửi tin và tải lịch sử theo khối, Alpine + SSE giữ phòng sống,
//! phòng riêng tư mã hoá ở client (chat.js) — server chỉ thấy ciphertext.

use std::collections::HashMap;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Path, Query, RawForm, State};
use axum::http::header::CONTENT_TYPE;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, CurrentUser};
use crate::chat;
use crate::error::AppError;
use crate::files::url_encode;
use crate::state::AppState;
use crate::templates::{
    BaseOption, ChatBadgeTemplate, ChatHitView, ChatMemberView, ChatMessageTemplate,
    ChatMessageView, ChatMessagesTemplate, ChatPageTemplate, ChatRoomItem, ChatRoomPageTemplate,
    ChatRoomView, ChatSearchTemplate, FileAttachView, FileOption, HtmlTemplate, NotFoundTemplate,
    UserOption, UserView,
};

// ---------- cấu trúc request ----------

#[derive(Deserialize)]
pub struct ChatPageQuery {
    pub err: Option<String>,
    pub ok: Option<String>,
}

#[derive(Deserialize)]
pub struct MessagesQuery {
    pub before: Option<String>,
    pub before_id: Option<String>,
}

/// Đọc form chat nhiều giá trị mỗi tên (file_ids / mention_names / members
/// lặp qua checkbox). Cùng lý do web_views dùng `parse_multi_form`:
/// serde_urlencoded không dựng được Vec từ form urlencoded của trình duyệt.
fn read_multi_form(raw: &Bytes) -> std::collections::HashMap<String, Vec<String>> {
    form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .fold(std::collections::HashMap::new(), |mut acc, (k, v)| {
            acc.entry(k).or_default().push(v);
            acc
        })
}

/// Lấy giá trị đầu tiên của một tên.
fn first<'a>(
    form: &'a std::collections::HashMap<String, Vec<String>>,
    key: &str,
) -> Option<&'a str> {
    form.get(key).and_then(|v| v.first()).map(String::as_str)
}

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: String,
}

// ---------- dựng view ----------

fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u
            .role_name
            .clone()
            .unwrap_or_else(|| "Thành viên".to_owned()),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".to_owned()),
        can_manage_members: current.can(crate::authz::MEMBER_MANAGE),
        can_read_audit: current.can(crate::authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

/// Nhãn thời gian tin nhắn: giờ hôm nay, ngược lại kèm ngày.
fn msg_time(t: chrono::DateTime<chrono::Utc>) -> String {
    let local = t.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    if local.date_naive() == today {
        local.format("%H:%M").to_string()
    } else {
        local.format("%d/%m %H:%M").to_string()
    }
}

/// Nhãn mốc đã xem của thành viên: giờ nếu trong hôm nay, ngày giờ nếu cũ.
fn read_time(t: chrono::DateTime<chrono::Utc>) -> String {
    let local = t.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    if local.date_naive() == today {
        local.format("%H:%M").to_string()
    } else {
        local.format("%d/%m/%Y %H:%M").to_string()
    }
}

/// Một dòng tin nhắn thành view hiển thị. Phòng riêng tư render placeholder
/// kèm ciphertext trong data-attribute để chat.js giải mã; đã xoá chỉ còn
/// dòng mờ "đã xoá".
fn message_view(
    m: &chat::MessageRow,
    me: Uuid,
    file_names: &HashMap<Uuid, String>,
    is_manager: bool,
) -> ChatMessageView {
    let deleted = m.deleted_at.is_some();
    let mine = m.author_id == me;
    let can_edit = mine
        && !deleted
        && m.edited_at.is_none()
        && chat::edit_allowed(m.created_at, chrono::Utc::now());
    let files = m
        .file_ids
        .iter()
        .map(|fid| FileAttachView {
            id: fid.to_string(),
            name: file_names.get(fid).cloned().unwrap_or_default(),
        })
        .collect();
    ChatMessageView {
        id: m.id.to_string(),
        author: String::new(), // gọi sau khi join users
        author_display: String::new(),
        mine,
        time: msg_time(m.created_at),
        body: if deleted {
            String::new()
        } else {
            m.body.clone()
        },
        enc: if deleted {
            String::new()
        } else {
            m.body_enc.clone().unwrap_or_default()
        },
        iv: if deleted {
            String::new()
        } else {
            m.iv.clone().unwrap_or_default()
        },
        files,
        edited: m.edited_at.is_some(),
        deleted,
        can_edit,
        can_delete: !deleted && (mine || is_manager),
        mentioned: m.mentions.contains(&me),
    }
}

/// Phòng + quyền truy cập: None khi không tồn tại hoặc không được vào
/// (không tiết lộ phòng riêng của người khác — coi như 404).
async fn room_access(
    state: &AppState,
    current: &CurrentUser,
    room_id: Uuid,
) -> Result<Option<(chat::RoomRow, bool, bool)>, AppError> {
    let Some(room) = chat::get_room(&state.pool, room_id).await? else {
        return Ok(None);
    };
    let mut member = chat::is_member(&state.pool, room_id, current.user.id).await?;
    if room.kind == "channel" && !member {
        // Kênh base nhìn thấy như chính base nó gắn vào: người dùng phải thuộc
        // base đó (chủ / admin / được gắn vai) — app.use là quyền tối thiểu
        // mọi role đều có nên không đủ (audit 1.1e).
        let base_ok = match room.base_id {
            Some(base) => crate::authz::can_access_base(&state.pool, current, base)
                .await
                .unwrap_or(false),
            None => true,
        };
        if !base_ok {
            return Ok(None);
        }
        chat::ensure_channel_member(&state.pool, &room, current.user.id).await?;
        member = true;
    }
    if !member {
        return Ok(None);
    }
    let manager = chat::is_manager(&state.pool, room_id, current.user.id).await?;
    Ok(Some((room, member, manager)))
}

/// Sidebar phòng dùng chung cho trang danh sách và trang phòng.
async fn room_list(
    state: &AppState,
    user: Uuid,
    active: Option<Uuid>,
) -> Result<Vec<ChatRoomItem>, AppError> {
    let rooms = chat::list_rooms(&state.pool, user).await?;
    Ok(rooms
        .into_iter()
        .map(|r| ChatRoomItem {
            id: r.id.to_string(),
            kind: r.kind,
            display: r.display,
            e2ee: r.e2ee,
            unread: r.unread,
            preview: r.preview,
            last_time: msg_time(r.last_message_at),
            active: Some(r.id) == active,
        })
        .collect())
}

/// Danh sách người dùng cho form tạo phòng; danh sách base cho form kênh.
async fn user_and_base_options(
    state: &AppState,
) -> Result<(Vec<UserOption>, Vec<BaseOption>), AppError> {
    let users: Vec<(Uuid, String)> =
        sqlx::query_as("select id, username from users where is_active order by username")
            .fetch_all(&state.pool)
            .await?;
    let bases: Vec<(Uuid, String)> =
        sqlx::query_as("select id, name from bases order by name limit 200")
            .fetch_all(&state.pool)
            .await?;
    Ok((
        users
            .into_iter()
            .map(|(id, username)| UserOption {
                id: id.to_string(),
                username,
            })
            .collect(),
        bases
            .into_iter()
            .map(|(id, name)| BaseOption {
                id: id.to_string(),
                name,
            })
            .collect(),
    ))
}

/// Tên hiển thị các tác giả trong một khối tin nhắn.
async fn author_names(
    pool: &sqlx::PgPool,
    msgs: &[chat::MessageRow],
) -> Result<HashMap<Uuid, (String, String)>, AppError> {
    let ids: Vec<Uuid> = msgs.iter().map(|m| m.author_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "select id, username, coalesce(display_name, '') from users where id = any($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, username, display)| (id, (username, display)))
        .collect())
}

/// Tên các tệp đính kèm trong khối tin nhắn.
async fn file_names(
    pool: &sqlx::PgPool,
    msgs: &[chat::MessageRow],
) -> Result<HashMap<Uuid, String>, AppError> {
    let ids: Vec<Uuid> = msgs
        .iter()
        .flat_map(|m| m.file_ids.iter().copied())
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as("select id, name from files where id = any($1)")
        .bind(&ids)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

// ---------- trang ----------

/// Trang chat không mở phòng: sidebar + điểm bắt đầu (tạo phòng, tìm kiếm).
pub async fn chat_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<ChatPageQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let rooms = room_list(&state, current.user.id, None).await?;
    let (users, bases) = user_and_base_options(&state).await?;
    Ok(HtmlTemplate(ChatPageTemplate {
        user: user_view(&current),
        rooms,
        users,
        bases,
        err: q.err.unwrap_or_default(),
    })
    .into_response())
}

/// Trang phòng đang mở: lịch sử mới nhất + soạn tin + thành viên. Mở phòng
/// đồng thời đánh dấu đã xem tới hiện tại.
pub async fn room_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    Query(q): Query<ChatPageQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let Some((room, _member, manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    chat::mark_read(&state.pool, room_id, current.user.id).await?;

    let (msgs, next) = chat::list_messages(&state.pool, room_id, None, chat::MESSAGE_PAGE).await?;
    let names = author_names(&state.pool, &msgs).await?;
    let files = file_names(&state.pool, &msgs).await?;
    let views: Vec<ChatMessageView> = msgs
        .iter()
        .map(|m| {
            let mut v = message_view(m, current.user.id, &files, manager);
            let (username, display) = names
                .get(&m.author_id)
                .cloned()
                .unwrap_or_else(|| ("?".to_owned(), String::new()));
            v.author = username;
            v.author_display = if display.is_empty() {
                v.author.clone()
            } else {
                display
            };
            v
        })
        .collect();

    // Thành viên + mốc đã xem của từng người.
    let member_rows: Vec<(Uuid, String, String, String, chrono::DateTime<chrono::Utc>)> =
        sqlx::query_as(
            "select u.id, u.username, coalesce(u.display_name, ''), mm.role, mm.last_read_at
             from chat_room_members mm join users u on u.id = mm.user_id
             where mm.room_id = $1
             order by mm.role, u.username",
        )
        .bind(room_id)
        .fetch_all(&state.pool)
        .await?;
    let members: Vec<ChatMemberView> = member_rows
        .into_iter()
        .map(|(id, username, display, role, last_read)| ChatMemberView {
            user_id: id.to_string(),
            display: if display.is_empty() {
                username.clone()
            } else {
                display
            },
            username,
            role,
            read_label: read_time(last_read),
        })
        .collect();

    // Tệp gần đây người dùng đọc được, để đính kèm.
    let file_rows: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, name from files
         where deleted_at is null and (owner_id = $1 or $2)
         order by updated_at desc limit 20",
    )
    .bind(current.user.id)
    .bind(current.can(authz::FILE_MANAGE))
    .fetch_all(&state.pool)
    .await?;
    let file_options: Vec<FileOption> = file_rows
        .into_iter()
        .map(|(id, name)| FileOption {
            id: id.to_string(),
            name,
        })
        .collect();

    let rooms = room_list(&state, current.user.id, Some(room_id)).await?;
    let title = room_title(&state, &room, current.user.id, &rooms).await?;
    let (users, bases) = user_and_base_options(&state).await?;
    Ok(HtmlTemplate(ChatRoomPageTemplate {
        user: user_view(&current),
        rooms,
        users,
        bases,
        room: ChatRoomView {
            room_id: room.id.to_string(),
            kind: room.kind.clone(),
            title,
            e2ee: room.e2ee_space.is_some(),
            space_id: room.e2ee_space.map(|s| s.to_string()).unwrap_or_default(),
            base_id: room.base_id.map(|b| b.to_string()).unwrap_or_default(),
            can_manage: manager,
            members,
            msgs: views,
            next: next.map(|(t, id)| (t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true), id.to_string())),
            file_options,
            can_send: true,
        },
        err: q.err.unwrap_or_default(),
        ok: q.ok.unwrap_or_default(),
    })
    .into_response())
}

/// Tiêu đề phòng: 1-1 lấy tên đối phương trong sidebar đã dựng sẵn.
async fn room_title(
    state: &AppState,
    room: &chat::RoomRow,
    me: Uuid,
    rooms: &[ChatRoomItem],
) -> Result<String, AppError> {
    if let Some(item) = rooms.iter().find(|r| r.id == room.id.to_string()) {
        return Ok(item.display.clone());
    }
    let other: Option<(String, String)> = sqlx::query_as(
        "select u.username, coalesce(u.display_name, '') as d
         from chat_room_members mm join users u on u.id = mm.user_id
         where mm.room_id = $1 and mm.user_id <> $2 limit 1",
    )
    .bind(room.id)
    .bind(me)
    .fetch_optional(&state.pool)
    .await?;
    Ok(other
        .map(|(u, d)| if d.is_empty() { u } else { d })
        .unwrap_or_else(|| room.name.clone()))
}

// ---------- fragment HTMX ----------

/// Khối tin nhắn cũ hơn: trả các dòng để nối lên đầu + nút "tải thêm"
/// thay thế qua hx-swap-oob.
pub async fn messages_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    Query(q): Query<MessagesQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let Some((_room, _member, manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    // Con trỏ thiếu một nửa hoặc sai định dạng phải là lỗi: trả 400 thay vì
    // trang mới nhất — nếu không HTMX nối khối mới nhất lên đầu và tin nhắn bị trùng.
    let bad_cursor = || -> Response {
        (
            axum::http::StatusCode::BAD_REQUEST,
            "con trỏ tin nhắn không hợp lệ",
        )
            .into_response()
    };
    let before = match (&q.before, &q.before_id) {
        (Some(t), Some(id)) => match (chrono::DateTime::parse_from_rfc3339(t), Uuid::parse_str(id))
        {
            (Ok(t), Ok(id)) => Some((t.with_timezone(&chrono::Utc), id)),
            _ => return Ok(bad_cursor()),
        },
        (None, None) => None,
        _ => return Ok(bad_cursor()),
    };
    let (msgs, next) =
        chat::list_messages(&state.pool, room_id, before, chat::MESSAGE_PAGE).await?;
    let names = author_names(&state.pool, &msgs).await?;
    let files = file_names(&state.pool, &msgs).await?;
    let views: Vec<ChatMessageView> = msgs
        .iter()
        .map(|m| {
            let mut v = message_view(m, current.user.id, &files, manager);
            let (username, display) = names
                .get(&m.author_id)
                .cloned()
                .unwrap_or_else(|| ("?".to_owned(), String::new()));
            v.author = username;
            v.author_display = if display.is_empty() {
                v.author.clone()
            } else {
                display
            };
            v
        })
        .collect();
    let body = ChatMessagesTemplate {
        room_id: room_id.to_string(),
        msgs: views,
        next: next.map(|(t, id)| (t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true), id.to_string())),
    }
    .render()
    .map_err(|e| AppError(anyhow::anyhow!("lỗi render khối tin nhắn: {e}")))?;
    Ok(([(CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response())
}

/// Một dòng tin nhắn — client fetch dòng này khi nhận sự kiện SSE message
/// (created / edited) để nối vào hoặc thay dòng đang có.
pub async fn message_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((room_id, message_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let Some((_room, _member, manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let Some(m) = chat::get_message(&state.pool, message_id).await? else {
        // Tin đã biến mất (phòng bị xoá giữa chừng): 204 — client giữ nguyên.
        return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
    };
    if m.room_id != room_id {
        return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
    }
    let names = author_names(&state.pool, std::slice::from_ref(&m)).await?;
    let files = file_names(&state.pool, std::slice::from_ref(&m)).await?;
    let mut v = message_view(&m, current.user.id, &files, manager);
    let (username, display) = names
        .get(&m.author_id)
        .cloned()
        .unwrap_or_else(|| ("?".to_owned(), String::new()));
    v.author = username;
    v.author_display = if display.is_empty() {
        v.author.clone()
    } else {
        display
    };
    Ok(HtmlTemplate(ChatMessageTemplate { msg: v }).into_response())
}

// ---------- thao tác ----------

/// Gửi tin: form thường (không JS) tải lại trang; HTMX / chat.js nhận về
/// đúng dòng tin mới để nối vào cuối danh sách.
pub async fn send_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = read_multi_form(&raw);
    let body = first(&form, "body").unwrap_or("").to_owned();
    let body_enc = first(&form, "body_enc").map(str::to_owned);
    let iv = first(&form, "iv").map(str::to_owned);
    let file_ids: Vec<Uuid> = form
        .get("file_ids")
        .map(|v| v.iter().filter_map(|s| Uuid::parse_str(s).ok()).collect())
        .unwrap_or_default();
    let mention_names: Vec<String> = form
        .get("mention_names")
        .map(|v| v.iter().map(|s| s.trim().to_lowercase()).collect())
        .unwrap_or_default();
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let back = format!("/app/chat/rooms/{room_id}");
    // Phòng riêng tư: @mention do client trích theo username — resolve sang
    // id (chỉ để tạo thông báo; nội dung vẫn là ciphertext).
    let explicit_mentions: Vec<Uuid> = if room.e2ee_space.is_some() && !mention_names.is_empty() {
        sqlx::query_scalar("select id from users where is_active and lower(username) = any($1)")
            .bind(&mention_names)
            .fetch_all(&state.pool)
            .await?
    } else {
        vec![]
    };
    let content = chat::MessageContent::new(&body, body_enc.as_deref(), iv.as_deref());
    match chat::send_message(
        &state,
        &room,
        current.user.id,
        &current.user.username,
        &content,
        file_ids.clone(),
        explicit_mentions,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(m) => {
            chat::mark_read(&state.pool, room_id, current.user.id).await?;
            if is_htmx(&headers) {
                let mut v = message_view(&m, current.user.id, &HashMap::new(), false);
                v.author = current.user.username.clone();
                v.author_display = if current.user.display_name.is_empty() {
                    current.user.username.clone()
                } else {
                    current.user.display_name.clone()
                };
                // Tên tệp đính kèm cho dòng vừa gửi.
                let files = file_names(&state.pool, std::slice::from_ref(&m)).await?;
                for f in v.files.iter_mut() {
                    if let Some(n) = files.get(&Uuid::parse_str(&f.id).ok().unwrap_or_default()) {
                        f.name = n.clone();
                    }
                }
                Ok(HtmlTemplate(ChatMessageTemplate { msg: v }).into_response())
            } else {
                Ok(Redirect::to(&back).into_response())
            }
        }
        Err(e) => {
            if is_htmx(&headers) {
                Ok((
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    format!("{:#}", e.0),
                )
                    .into_response())
            } else {
                Ok(
                    Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                        .into_response(),
                )
            }
        }
    }
}

/// Sửa tin trong vòng 5 phút — chỉ tác giả. HTMX nhận lại dòng đã sửa.
pub async fn edit_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((room_id, message_id)): Path<(Uuid, Uuid)>,
    headers: axum::http::HeaderMap,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = read_multi_form(&raw);
    let body = first(&form, "body").unwrap_or("").to_owned();
    let body_enc = first(&form, "body_enc").map(str::to_owned);
    let iv = first(&form, "iv").map(str::to_owned);
    let Some((room, _member, manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let back = format!("/app/chat/rooms/{room_id}");
    let Some(m) = chat::get_message(&state.pool, message_id).await? else {
        return Ok(Redirect::to(&back).into_response());
    };
    if m.room_id != room_id {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    }
    let content = chat::MessageContent::new(&body, body_enc.as_deref(), iv.as_deref());
    match chat::edit_message(
        &state,
        &room,
        &m,
        current.user.id,
        &current.user.username,
        &content,
    )
    .await
    {
        Ok(m) => {
            if is_htmx(&headers) {
                let names = author_names(&state.pool, std::slice::from_ref(&m)).await?;
                let mut v = message_view(&m, current.user.id, &HashMap::new(), manager);
                let (username, display) = names
                    .get(&m.author_id)
                    .cloned()
                    .unwrap_or_else(|| ("?".to_owned(), String::new()));
                v.author = username;
                v.author_display = if display.is_empty() {
                    v.author.clone()
                } else {
                    display
                };
                Ok(HtmlTemplate(ChatMessageTemplate { msg: v }).into_response())
            } else {
                Ok(Redirect::to(&back).into_response())
            }
        }
        Err(e) => {
            if is_htmx(&headers) {
                Ok((
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    format!("{:#}", e.0),
                )
                    .into_response())
            } else {
                Ok(
                    Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                        .into_response(),
                )
            }
        }
    }
}

/// Xoá mềm tin: tác giả hoặc manager. HTMX nhận lại dòng "đã xoá".
pub async fn delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((room_id, message_id)): Path<(Uuid, Uuid)>,
    headers: axum::http::HeaderMap,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let back = format!("/app/chat/rooms/{room_id}");
    let Some(m) = chat::get_message(&state.pool, message_id).await? else {
        return Ok(Redirect::to(&back).into_response());
    };
    if m.room_id != room_id {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    }
    match chat::delete_message(&state, &room, &m, current.user.id, &current.user.username).await {
        Ok(()) => {
            let mut m = m;
            m.deleted_at = Some(chrono::Utc::now());
            if is_htmx(&headers) {
                let names = author_names(&state.pool, std::slice::from_ref(&m)).await?;
                let mut v = message_view(&m, current.user.id, &HashMap::new(), false);
                let (username, display) = names
                    .get(&m.author_id)
                    .cloned()
                    .unwrap_or_else(|| ("?".to_owned(), String::new()));
                v.author = username;
                v.author_display = if display.is_empty() {
                    v.author.clone()
                } else {
                    display
                };
                Ok(HtmlTemplate(ChatMessageTemplate { msg: v }).into_response())
            } else {
                Ok(Redirect::to(&back).into_response())
            }
        }
        Err(e) => Ok(
            Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                .into_response(),
        ),
    }
}

/// Đánh dấu đã xem: gọi khi mở trang (server tự làm) và khi đang xem có
/// tin mới đến (chat.js tự POST).
pub async fn read_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    chat::mark_read(&state.pool, room_id, current.user.id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// Tín hiệu đang gõ: tương tự presence của view, không cần token
/// (urlencoded cùng nguồn qua sec-fetch-site).
pub async fn typing_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    let form = read_multi_form(&raw);
    let conn = first(&form, "conn").and_then(|c| c.parse::<u64>().ok());
    let typing = first(&form, "typing").is_some_and(|v| v == "1" || v == "true");
    if let Some(conn) = conn {
        state.hub.set_typing(room_id, conn, current.user.id, typing);
    }
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

// ---------- SSE ----------

/// Kênh SSE của phòng chat — dùng lại hub G7: presence chung, sự kiện
/// `message` (created / edited / deleted) cho tin nhắn.
pub async fn room_events(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    if room_access(&state, &current, room_id).await?.is_none() {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    }
    let Some((_conn, rx)) = state.hub.join_chat(
        room_id,
        current.user.id,
        &current.user.username,
        &current.user.display_name,
    ) else {
        return Ok((
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "phòng đang quá đông, thử lại sau",
        )
            .into_response());
    };
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let sse = Event::default().event(ev.name).data(ev.data);
            (Ok::<_, std::convert::Infallible>(sse), rx)
        })
    });
    let mut res = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(5))
                .text("ping"),
        )
        .into_response();
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

// ---------- quản trị phòng ----------

/// Tạo phòng: 1-1 theo username, nhóm theo tên + thành viên, kênh theo base.
/// Form đọc qua RawForm: nhóm gửi nhiều checkbox trùng tên `members` mà
/// serde_urlencoded không gom được thành Vec (giống attachment của view).
pub async fn create_room_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = read_multi_form(&raw);
    let kind = first(&form, "kind").unwrap_or("").to_owned();
    let username = first(&form, "username").unwrap_or("").trim().to_owned();
    let name = first(&form, "name").unwrap_or("").trim().to_owned();
    let members: Vec<String> = form
        .get("members")
        .map(|v| v.iter().map(|m| m.trim().to_lowercase()).collect())
        .unwrap_or_default();
    let base_id = first(&form, "base_id").and_then(|s| Uuid::parse_str(s).ok());
    let back = "/app/chat";
    let result = match kind.as_str() {
        "direct" => {
            if username.is_empty() {
                return Ok(Redirect::to(&format!(
                    "{back}?err={}",
                    url_encode("chọn người để bắt đầu 1-1")
                ))
                .into_response());
            }
            let other: Option<Uuid> = sqlx::query_scalar(
                "select id from users where lower(username) = lower($1) and is_active",
            )
            .bind(&username)
            .fetch_optional(&state.pool)
            .await?;
            match other {
                Some(other) => chat::create_direct(&state.pool, current.user.id, other).await,
                None => Err(AppError(anyhow::anyhow!("không tìm thấy người dùng"))),
            }
        }
        "group" => {
            let member_ids: Vec<Uuid> = sqlx::query_scalar(
                "select id from users where is_active and lower(username) = any($1)",
            )
            .bind(&members)
            .fetch_all(&state.pool)
            .await?;
            chat::create_group(&state.pool, current.user.id, &name, &member_ids).await
        }
        "channel" => {
            let Some(base_id) = base_id else {
                return Ok(Redirect::to(&format!(
                    "{back}?err={}",
                    url_encode("kênh cần chọn base")
                ))
                .into_response());
            };
            // Ai cũng gắn được kênh vào base người khác rồi thành manager
            // (audit 1.1e): chỉ người thuộc base mới tạo kênh cho base đó.
            match crate::authz::can_access_base(&state.pool, &current, base_id).await {
                Ok(true) => {}
                _ => {
                    return Ok(Redirect::to(&format!(
                        "{back}?err={}",
                        url_encode("bạn không có quyền với base này")
                    ))
                    .into_response());
                }
            }
            chat::create_channel(&state.pool, current.user.id, &name, base_id).await
        }
        _ => Err(AppError(anyhow::anyhow!("loại phòng không hợp lệ"))),
    };
    match result {
        Ok(room) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "chat.room_created",
                &format!("{} {}", room.kind, room.id),
                serde_json::json!({ "room_id": room.id, "kind": room.kind }),
                None,
            )
            .await?;
            Ok(Redirect::to(&format!("/app/chat/rooms/{}", room.id)).into_response())
        }
        Err(e) => Ok(
            Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                .into_response(),
        ),
    }
}

/// Thêm thành viên vào phòng nhóm / kênh (manager).
pub async fn member_add_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let form = read_multi_form(&raw);
    let username = first(&form, "username").unwrap_or("").trim().to_owned();
    let back = format!("/app/chat/rooms/{room_id}");
    let member: Option<Uuid> =
        sqlx::query_scalar("select id from users where lower(username) = lower($1) and is_active")
            .bind(&username)
            .fetch_optional(&state.pool)
            .await?;
    match member {
        Some(member) => match chat::add_member(&state.pool, &room, current.user.id, member).await {
            Ok(()) => Ok(Redirect::to(&back).into_response()),
            Err(e) => Ok(Redirect::to(&format!(
                "{back}?err={}",
                url_encode(&format!("{:#}", e.0))
            ))
            .into_response()),
        },
        None => Ok(Redirect::to(&format!(
            "{back}?err={}",
            url_encode("không tìm thấy người dùng")
        ))
        .into_response()),
    }
}

/// Gỡ thành viên (manager, không gỡ được manager khác).
pub async fn member_remove_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let form = read_multi_form(&raw);
    let user_id = first(&form, "user_id").and_then(|s| Uuid::parse_str(s).ok());
    let Some(user_id) = user_id else {
        return Ok(Redirect::to(&format!("/app/chat/rooms/{room_id}")).into_response());
    };
    let back = format!("/app/chat/rooms/{room_id}");
    match chat::remove_member(&state.pool, &room, current.user.id, user_id).await {
        Ok(()) => Ok(Redirect::to(&back).into_response()),
        Err(e) => Ok(
            Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                .into_response(),
        ),
    }
}

/// Rời phòng nhóm / kênh.
pub async fn leave_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    match chat::leave_room(&state.pool, &room, current.user.id).await {
        Ok(()) => Ok(Redirect::to("/app/chat").into_response()),
        Err(e) => Ok(Redirect::to(&format!(
            "/app/chat/rooms/{room_id}?err={}",
            url_encode(&format!("{:#}", e.0))
        ))
        .into_response()),
    }
}

/// Đổi tên phòng nhóm / kênh (manager).
pub async fn rename_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let form = read_multi_form(&raw);
    let name = first(&form, "name").unwrap_or("").to_owned();
    let back = format!("/app/chat/rooms/{room_id}");
    match chat::rename_room(&state.pool, &room, current.user.id, &name).await {
        Ok(()) => Ok(Redirect::to(&back).into_response()),
        Err(e) => Ok(
            Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                .into_response(),
        ),
    }
}

/// Xoá phòng (manager) — CASCADE dọn thành viên, tin nhắn, DEK bọc.
pub async fn room_delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    match chat::delete_room(&state.pool, &room, current.user.id).await {
        Ok(()) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "chat.room_deleted",
                &format!("{} {}", room.kind, room.id),
                serde_json::json!({ "room_id": room.id }),
                None,
            )
            .await?;
            Ok(Redirect::to("/app/chat").into_response())
        }
        Err(e) => Ok(Redirect::to(&format!(
            "/app/chat/rooms/{room_id}?err={}",
            url_encode(&format!("{:#}", e.0))
        ))
        .into_response()),
    }
}

/// Bật riêng tư: tạo không gian khoá G13 kind 'chat' cho phòng nhóm;
/// client manager bọc DEK cho từng thiết bị thành viên ngay sau đó.
pub async fn private_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some((room, _member, _manager)) = room_access(&state, &current, room_id).await? else {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            HtmlTemplate(NotFoundTemplate),
        )
            .into_response());
    };
    let back = format!("/app/chat/rooms/{room_id}");
    match chat::enable_private(&state.pool, &room, current.user.id).await {
        Ok(space_id) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "chat.private_enabled",
                &format!("chat {}", room.id),
                serde_json::json!({ "room_id": room.id, "space_id": space_id }),
                None,
            )
            .await?;
            Ok(Redirect::to(&format!("{back}?ok=private")).into_response())
        }
        Err(e) => Ok(
            Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                .into_response(),
        ),
    }
}

// ---------- tìm kiếm + badge ----------

/// Tìm tin nhắn: FTS + lọc quyền ngay trong truy vấn.
pub async fn search_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<SearchQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let query = q.q.trim().to_owned();
    let hits = chat::search_messages(&state.pool, current.user.id, &query).await?;
    let views: Vec<ChatHitView> = hits
        .into_iter()
        .map(|h| ChatHitView {
            room_id: h.room_id.to_string(),
            room: h.room,
            snippet: h.snippet,
            time: msg_time(h.created_at),
        })
        .collect();
    Ok(HtmlTemplate(ChatSearchTemplate {
        user: user_view(&current),
        query,
        hits: views,
    })
    .into_response())
}

/// Badge số tin chưa đọc cho thanh ứng dụng — nạp lười như badge thông báo.
pub async fn chat_badge(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let unread = chat::total_unread(&state.pool, current.user.id).await?;
    Ok(HtmlTemplate(ChatBadgeTemplate { unread }).into_response())
}

// ---------- trợ giúp ----------

fn is_htmx(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("hx-request")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}
