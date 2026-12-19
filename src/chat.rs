//! G14 — Chat nội bộ: phòng 1-1, nhóm và kênh gắn base.
//!
//! Phòng và tin nhắn lưu ở `chat_rooms` / `chat_messages`; quyền không dựng
//! bảng riêng: gửi tin cần `app.use` như mọi ứng dụng, quản trị phòng thuộc
//! manager (người tạo), kênh nhìn thấy như chính base nó gắn vào. Realtime
//! đi qua đúng hub SSE của G7 (`join_chat` / `publish_chat`), presence ai
//! đang gõ là trạng thái `typing` của peer.
//!
//! Phòng riêng tư mã hoá đầu-cuối theo G13: tin nhắn lên server chỉ có
//! `body_enc` + `iv` (AES-GCM của client bọc DEK không gian `chat`), `body`
//! để trống nên FTS không đánh chỉ mục và dump DB không suy ra được nội
//! dung. Tìm kiếm phòng thường lọc quyền ngay trong WHERE — chỉ trả tin của
//! phòng người dùng là thành viên, hoặc kênh công khai của base.

use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::comments::mention_candidates;
use crate::error::AppError;
use crate::state::AppState;

/// Hàng `list_rooms`: đủ thứ để dựng RoomSummary sau khi gom tên phụ.
type RoomListRow = (
    Uuid,
    String,
    String,
    Option<Uuid>,
    Option<Uuid>,
    DateTime<Utc>,
    Option<String>,
    Option<String>,
    i64,
);

/// Hàng `search_messages`: message + phòng chứa nó.
type SearchRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    Option<Uuid>,
    DateTime<Utc>,
);

/// Tin nhắn tối đa 4.000 ký tự — chat ngắn hơn bình luận nhưng vẫn cần trần.
pub const BODY_MAX_CHARS: usize = 4000;

/// Ciphertext + nonce tối đa 8.192 / 64 ký tự base64 sau khi mã hoá AES-GCM.
const ENC_MAX_CHARS: usize = 8192;
const IV_MAX_CHARS: usize = 64;

/// Sửa được trong vòng 5 phút kể từ lúc gửi (tiêu chí G14).
pub const EDIT_WINDOW_SECS: i64 = 300;

/// Số tin nhắn nạp mỗi khối khi mở phòng / tải lịch sử.
pub const MESSAGE_PAGE: i64 = 50;

/// Tối đa kết quả tìm kiếm tin nhắn trả về.
const SEARCH_LIMIT: i64 = 20;

/// Số tệp đính kèm tối đa cho một tin nhắn.
const ATTACH_MAX: usize = 10;

// ---------- mô hình đọc từ DB ----------

#[derive(sqlx::FromRow, Clone)]
pub struct RoomRow {
    pub id: Uuid,
    pub kind: String,
    pub name: String,
    /// Kênh gắn base — dùng cho link về base trong trang phòng.
    pub base_id: Option<Uuid>,
    pub e2ee_space: Option<Uuid>,
    /// Người tạo phòng — NULL khi người tạo đã rời hệ thống (migration 0022
    /// đặt on delete set null); phòng vẫn sống và manager khác điều hành.
    #[allow(dead_code)]
    pub created_by: Option<Uuid>,
    #[allow(dead_code)]
    pub last_message_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow, Clone)]
pub struct MessageRow {
    pub id: Uuid,
    pub room_id: Uuid,
    pub author_id: Uuid,
    pub body: String,
    pub body_enc: Option<String>,
    pub iv: Option<String>,
    pub file_ids: Vec<Uuid>,
    pub mentions: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
}

/// Một phòng trong danh sách sidebar, đã gộp đủ thứ để hiển thị.
#[derive(Clone)]
pub struct RoomSummary {
    pub id: Uuid,
    pub kind: String,
    /// Tên hiển thị: tên phòng nhóm / kênh, hoặc tên đối phương với 1-1.
    pub display: String,
    pub e2ee: bool,
    pub unread: i64,
    pub last_message_at: DateTime<Utc>,
    /// Đoạn xem trước của tin cuối: plaintext phòng thường, nhãn mã hoá với riêng tư.
    pub preview: String,
}

/// Kết quả tìm kiếm tin nhắn.
pub struct ChatHit {
    pub room_id: Uuid,
    /// Tên hiển thị phòng chứa tin.
    pub room: String,
    pub snippet: String,
    pub created_at: DateTime<Utc>,
}

/// Thiết bị công khai của thành viên phòng — cho client manager bọc DEK
/// phòng riêng tư (khóa công khai không phải bí mật, ai cũng đọc được).
pub struct DevicePub {
    pub device_id: Uuid,
    pub user_id: Uuid,
    pub public_jwk: String,
}

// ---------- thuần logic (dễ kiểm thử) ----------

/// Khoá dedupe phòng 1-1: hai uuid sắp xếp tăng dần, nối bằng '|'.
pub fn direct_key(a: Uuid, b: Uuid) -> String {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    format!("{lo}|{hi}")
}

/// Còn sửa được không: trong vòng [`EDIT_WINDOW_SECS`] tính từ lúc gửi.
pub fn edit_allowed(created: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let age = now.signed_duration_since(created);
    age.num_seconds() <= EDIT_WINDOW_SECS && age.num_seconds() >= 0
}

/// Đoạn xem trước: 80 ký tự đầu, cắt tại ranh giới ký tự UTF-8 an toàn.
pub fn preview_of(body: &str) -> String {
    body.trim().chars().take(80).collect()
}

// ---------- phòng ----------

/// Danh sách phòng của người dùng: phòng 1-1 / nhóm đã là thành viên, cộng
/// mọi kênh base (kênh hiện như chính base — ai xem được base thì thấy kênh).
pub async fn list_rooms(pool: &PgPool, user: Uuid) -> Result<Vec<RoomSummary>, AppError> {
    let rows: Vec<RoomListRow> = sqlx::query_as(
        "select r.id, r.kind, r.name, r.base_id, r.e2ee_space, r.last_message_at,
                    lm.body, lm.body_enc,
                    coalesce(unread.c, 0)
             from (
                 select r.* from chat_rooms r
                 join chat_room_members m on m.room_id = r.id and m.user_id = $1
                 union
                 select r.* from chat_rooms r where r.kind = 'channel'
             ) r
             left join lateral (
                 select body, body_enc from chat_messages
                 where room_id = r.id and deleted_at is null
                 order by created_at desc limit 1
             ) lm on true
             left join lateral (
                 select count(*) as c from chat_messages m2
                 where m2.room_id = r.id and m2.deleted_at is null
                   and m2.author_id <> $1
                   and m2.created_at > coalesce(
                       (select last_read_at from chat_room_members
                        where room_id = r.id and user_id = $1),
                       timestamp '2000-01-01')
             ) unread on true
             order by r.last_message_at desc
             limit 200",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(vec![]);
    }

    // Tên hiển thị: 1-1 lấy tên đối phương, nhóm / kênh lấy tên phòng; kênh
    // ghép thêm tên base. Lấy một lượt cho cả danh sách.
    let room_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let others: Vec<(Uuid, String, String)> = sqlx::query_as(
        "select mm.room_id, u.username, coalesce(u.display_name, '') as display_name
         from chat_room_members mm join users u on u.id = mm.user_id
         where mm.user_id <> $1 and mm.room_id = any($2)",
    )
    .bind(user)
    .bind(&room_ids)
    .fetch_all(pool)
    .await?;
    let base_ids: Vec<Uuid> = rows.iter().filter_map(|r| r.3).collect();
    let bases: Vec<(Uuid, String)> = if base_ids.is_empty() {
        vec![]
    } else {
        sqlx::query_as("select id, name from bases where id = any($1)")
            .bind(&base_ids)
            .fetch_all(pool)
            .await?
    };

    let mut out = Vec::with_capacity(rows.len());
    for (id, kind, name, base_id, e2ee_space, last_at, body, body_enc, unread) in rows {
        let display = match kind.as_str() {
            "direct" => others
                .iter()
                .find(|(rid, _, _)| *rid == id)
                .map(|(_, u, d)| if d.is_empty() { u.clone() } else { d.clone() })
                .unwrap_or_else(|| "1-1".to_owned()),
            "channel" => {
                let base = bases
                    .iter()
                    .find(|(bid, _)| Some(*bid) == base_id)
                    .map(|(_, n)| n.as_str())
                    .unwrap_or("");
                if base.is_empty() {
                    format!("#{name}")
                } else {
                    format!("{base} · #{name}")
                }
            }
            _ => name,
        };
        let preview = match (&body, &body_enc) {
            (_, Some(_)) => crate::i18n::tr("Tin nhắn đã mã hoá"),
            (Some(b), None) if !b.trim().is_empty() => preview_of(b),
            _ => String::new(),
        };
        out.push(RoomSummary {
            id,
            kind,
            display,
            e2ee: e2ee_space.is_some(),
            unread,
            last_message_at: last_at,
            preview,
        });
    }
    Ok(out)
}

pub async fn get_room(pool: &PgPool, room_id: Uuid) -> Result<Option<RoomRow>, AppError> {
    let row: Option<RoomRow> = sqlx::query_as(
        "select id, kind, name, base_id, e2ee_space, created_by, last_message_at
         from chat_rooms where id = $1",
    )
    .bind(room_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Người dùng có phải thành viên phòng không.
pub async fn is_member(pool: &PgPool, room_id: Uuid, user: Uuid) -> Result<bool, AppError> {
    let ok: bool = sqlx::query_scalar(
        "select exists (select 1 from chat_room_members where room_id = $1 and user_id = $2)",
    )
    .bind(room_id)
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(ok)
}

/// Người dùng có phải manager phòng không (người tạo / được trao vai).
pub async fn is_manager(pool: &PgPool, room_id: Uuid, user: Uuid) -> Result<bool, AppError> {
    let ok: bool = sqlx::query_scalar(
        "select exists (
            select 1 from chat_room_members
            where room_id = $1 and user_id = $2 and role = 'manager'
        )",
    )
    .bind(room_id)
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(ok)
}

/// Kênh tự nạp thành viên khi người dùng lần đầu mở / gửi tin — hàng thành
/// viên cần có để theo dõi mốc đã xem.
pub async fn ensure_channel_member(
    pool: &PgPool,
    room: &RoomRow,
    user: Uuid,
) -> Result<(), AppError> {
    if room.kind != "channel" {
        return Ok(());
    }
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         values ($1, $2, 'member') on conflict do nothing",
    )
    .bind(room.id)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

/// Mở phòng 1-1: dedupe bằng direct_key nên hai chiều mở cùng một phòng.
pub async fn create_direct(pool: &PgPool, creator: Uuid, other: Uuid) -> Result<RoomRow, AppError> {
    if creator == other {
        return Err(AppError(anyhow::anyhow!("không thể nhắn cho chính mình")));
    }
    let exists: bool =
        sqlx::query_scalar("select exists (select 1 from users where id = $1 and is_active)")
            .bind(other)
            .fetch_one(pool)
            .await?;
    if !exists {
        return Err(AppError(anyhow::anyhow!(
            "người dùng không tồn tại hoặc không còn hoạt động"
        )));
    }
    let key = direct_key(creator, other);
    let room: RoomRow = sqlx::query_as(
        "insert into chat_rooms (kind, name, direct_key, created_by)
         values ('direct', '', $3, $1)
         on conflict (direct_key) do update set last_message_at = chat_rooms.last_message_at
         returning id, kind, name, base_id, e2ee_space, created_by, last_message_at",
    )
    .bind(creator)
    .bind(other)
    .bind(&key)
    .fetch_one(pool)
    .await?;
    // Cả hai vào phòng với vai member — phòng 1-1 không cần manager.
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         values ($1, $2, 'member'), ($1, $3, 'member')
         on conflict do nothing",
    )
    .bind(room.id)
    .bind(creator)
    .bind(other)
    .execute(pool)
    .await?;
    Ok(room)
}

/// Tạo phòng nhóm: người tạo là manager, danh sách thành viên theo username.
pub async fn create_group(
    pool: &PgPool,
    creator: Uuid,
    name: &str,
    member_ids: &[Uuid],
) -> Result<RoomRow, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(AppError(anyhow::anyhow!("tên phòng nhóm cần 1–80 ký tự")));
    }
    if member_ids.is_empty() {
        return Err(AppError(anyhow::anyhow!(
            "phòng nhóm cần ít nhất một thành viên"
        )));
    }
    let room: RoomRow = sqlx::query_as(
        "insert into chat_rooms (kind, name, created_by)
         values ('group', $2, $1)
         returning id, kind, name, base_id, e2ee_space, created_by, last_message_at",
    )
    .bind(creator)
    .bind(name)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         values ($1, $2, 'manager') on conflict do nothing",
    )
    .bind(room.id)
    .bind(creator)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         select $1, u.id, 'member' from users u
         where u.id = any($2) and u.is_active and u.id <> $3
         on conflict do nothing",
    )
    .bind(room.id)
    .bind(member_ids)
    .bind(creator)
    .execute(pool)
    .await?;
    Ok(room)
}

/// Tạo kênh gắn base: ai xem được base thì thấy kênh; người tạo làm manager.
pub async fn create_channel(
    pool: &PgPool,
    creator: Uuid,
    name: &str,
    base_id: Uuid,
) -> Result<RoomRow, AppError> {
    let name = name.trim().trim_start_matches('#');
    if name.is_empty() || name.chars().count() > 80 {
        return Err(AppError(anyhow::anyhow!("tên kênh cần 1–80 ký tự")));
    }
    let has_base: bool = sqlx::query_scalar("select exists (select 1 from bases where id = $1)")
        .bind(base_id)
        .fetch_one(pool)
        .await?;
    if !has_base {
        return Err(AppError(anyhow::anyhow!("base không tồn tại")));
    }
    let room: RoomRow = sqlx::query_as(
        "insert into chat_rooms (kind, name, base_id, created_by)
         values ('channel', $3, $2, $1)
         returning id, kind, name, base_id, e2ee_space, created_by, last_message_at",
    )
    .bind(creator)
    .bind(base_id)
    .bind(name)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         values ($1, $2, 'manager') on conflict do nothing",
    )
    .bind(room.id)
    .bind(creator)
    .execute(pool)
    .await?;
    Ok(room)
}

/// Thêm thành viên vào phòng nhóm / kênh — manager mới được thêm.
pub async fn add_member(
    pool: &PgPool,
    room: &RoomRow,
    manager: Uuid,
    member: Uuid,
) -> Result<(), AppError> {
    if room.kind == "direct" {
        return Err(AppError(anyhow::anyhow!(
            "phòng 1-1 không thêm được thành viên"
        )));
    }
    if !is_manager(pool, room.id, manager).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ manager phòng mới thêm được thành viên"
        )));
    }
    sqlx::query(
        "insert into chat_room_members (room_id, user_id, role)
         select $1, u.id, 'member' from users u
         where u.id = $2 and u.is_active
         on conflict do nothing",
    )
    .bind(room.id)
    .bind(member)
    .execute(pool)
    .await?;
    Ok(())
}

/// Gỡ thành viên (manager phòng được gỡ, manager không bị gỡ — người tạo
/// phòng luôn ở lại để phòng không mồ côi).
pub async fn remove_member(
    pool: &PgPool,
    room: &RoomRow,
    manager: Uuid,
    member: Uuid,
) -> Result<(), AppError> {
    if !is_manager(pool, room.id, manager).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ manager phòng mới gỡ được thành viên"
        )));
    }
    let n = sqlx::query(
        "delete from chat_room_members where room_id = $1 and user_id = $2 and role = 'member'",
    )
    .bind(room.id)
    .bind(member)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError(anyhow::anyhow!(
            "không gỡ được: thành viên không có hoặc là manager"
        )));
    }
    Ok(())
}

/// Rời phòng nhóm / kênh (tự gỡ mình); phòng 1-1 không rời — chỉ xoá cả phòng.
pub async fn leave_room(pool: &PgPool, room: &RoomRow, user: Uuid) -> Result<(), AppError> {
    if room.kind == "direct" {
        return Err(AppError(anyhow::anyhow!(
            "phòng 1-1 không rời được; xoá phòng nếu muốn"
        )));
    }
    sqlx::query(
        "delete from chat_room_members where room_id = $1 and user_id = $2 and role = 'member'",
    )
    .bind(room.id)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

/// Đổi tên phòng nhóm / kênh — manager.
pub async fn rename_room(
    pool: &PgPool,
    room: &RoomRow,
    manager: Uuid,
    name: &str,
) -> Result<(), AppError> {
    if room.kind == "direct" {
        return Err(AppError(anyhow::anyhow!("phòng 1-1 không có tên để đổi")));
    }
    if !is_manager(pool, room.id, manager).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ manager phòng mới đổi được tên"
        )));
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(AppError(anyhow::anyhow!("tên phòng cần 1–80 ký tự")));
    }
    sqlx::query("update chat_rooms set name = $2 where id = $1")
        .bind(room.id)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(())
}

/// Xoá phòng — manager. CASCADE dọn thành viên, tin nhắn, DEK bọc của space.
pub async fn delete_room(pool: &PgPool, room: &RoomRow, manager: Uuid) -> Result<(), AppError> {
    if !is_manager(pool, room.id, manager).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ manager phòng mới xoá được phòng"
        )));
    }
    sqlx::query("delete from chat_rooms where id = $1")
        .bind(room.id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Bật riêng tư cho phòng nhóm: tạo không gian khoá G13 kind 'chat', từ đó
/// tin nhắn lên server chỉ còn ciphertext. Chỉ manager, và không áp cho
/// kênh (kênh mở theo base, ai cũng vào — không giữ được bí mật).
pub async fn enable_private(
    pool: &PgPool,
    room: &RoomRow,
    manager: Uuid,
) -> Result<Uuid, AppError> {
    if room.kind == "channel" {
        return Err(AppError(anyhow::anyhow!(
            "kênh gắn base không thể là phòng riêng tư"
        )));
    }
    if !is_manager(pool, room.id, manager).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ manager phòng mới bật được riêng tư"
        )));
    }
    if let Some(space) = room.e2ee_space {
        return Ok(space);
    }
    let space = crate::e2ee::create_space(pool, manager, "chat", room.id).await?;
    sqlx::query("update chat_rooms set e2ee_space = $2 where id = $1")
        .bind(room.id)
        .bind(space.id)
        .execute(pool)
        .await?;
    Ok(space.id)
}

// ---------- tin nhắn ----------

/// Nội dung một lần gửi / sửa: plaintext hoặc ciphertext + nonce (phòng
/// riêng tư) — cùng một hình thức validate cho cả hai luồng.
pub struct MessageContent {
    pub body: String,
    pub body_enc: Option<String>,
    pub iv: Option<String>,
}

impl MessageContent {
    pub fn new(body: &str, body_enc: Option<&str>, iv: Option<&str>) -> Self {
        MessageContent {
            body: body.trim().to_owned(),
            body_enc: body_enc.map(str::to_owned),
            iv: iv.map(str::to_owned),
        }
    }
}

/// Kiểm tra nội dung theo loại phòng: phòng thường nhận plaintext, phòng
/// riêng tư nhận cặp ciphertext + nonce. Trả (body, body_enc, iv) đã chuẩn.
fn validate_content(
    content: &MessageContent,
    enc: bool,
) -> Result<(String, Option<String>, Option<String>), AppError> {
    let MessageContent { body, body_enc, iv } = content;
    if body.chars().count() > BODY_MAX_CHARS {
        return Err(AppError(anyhow::anyhow!(
            "tin nhắn tối đa {BODY_MAX_CHARS} ký tự"
        )));
    }
    if !enc && (body_enc.is_some() || iv.is_some()) {
        return Err(AppError(anyhow::anyhow!(
            "phòng không mã hoá — không nhận ciphertext"
        )));
    }
    if enc {
        match (body_enc.as_deref(), iv.as_deref()) {
            (Some(c), Some(n)) => {
                if c.is_empty() || n.is_empty() {
                    return Err(AppError(anyhow::anyhow!("ciphertext hoặc nonce rỗng")));
                }
                if c.len() > ENC_MAX_CHARS || n.len() > IV_MAX_CHARS {
                    return Err(AppError(anyhow::anyhow!(
                        "ciphertext quá lớn so với giới hạn tin nhắn"
                    )));
                }
                Ok((String::new(), Some(c.to_owned()), Some(n.to_owned())))
            }
            (None, None) if body.is_empty() => Ok((String::new(), None, None)),
            (None, None) => Err(AppError(anyhow::anyhow!(
                "phòng riêng tư cần nội dung đã mã hoá"
            ))),
            _ => Err(AppError(anyhow::anyhow!(
                "ciphertext và nonce phải đi cùng nhau"
            ))),
        }
    } else {
        Ok((body.clone(), None, None))
    }
}

/// Gửi một tin nhắn: validate nội dung / tệp / mention, ghi DB,
/// cập nhật mốc phòng, đẩy realtime và thông báo người được nhắc.
#[allow(clippy::too_many_arguments)]
pub async fn send_message(
    state: &AppState,
    room: &RoomRow,
    author: Uuid,
    author_name: &str,
    content: &MessageContent,
    file_ids: Vec<Uuid>,
    explicit_mentions: Vec<Uuid>,
    can_manage_files: bool,
) -> Result<MessageRow, AppError> {
    let enc = room.e2ee_space.is_some();
    if content.body.is_empty() && content.body_enc.is_none() && file_ids.is_empty() {
        return Err(AppError(anyhow::anyhow!("tin nhắn không được để trống")));
    }
    if file_ids.len() > ATTACH_MAX {
        return Err(AppError(anyhow::anyhow!(
            "đính kèm tối đa {ATTACH_MAX} tệp"
        )));
    }
    let (body, body_enc, iv) = validate_content(content, enc)?;

    // Tệp đính kèm từ kho: tồn tại, chưa xoá, và người gửi đọc được.
    if !file_ids.is_empty() {
        let seen: Vec<Uuid> = sqlx::query_scalar(
            "select id from files
             where id = any($1) and deleted_at is null and (owner_id = $2 or $3)",
        )
        .bind(&file_ids)
        .bind(author)
        .bind(can_manage_files)
        .fetch_all(&state.pool)
        .await?;
        if seen.len() != file_ids.len() {
            return Err(AppError(anyhow::anyhow!(
                "tệp đính kèm không tồn tại hoặc bạn không có quyền đọc"
            )));
        }
    }

    // Mention: phòng thường so khớp @username trong nội dung (như bình luận);
    // phòng riêng tư client tự trích rồi gửi danh sách id (nội dung là ciphertext,
    // server không đọc được để bóc @).
    let mention_ids: Vec<Uuid> = if enc {
        // Mention do client gửi lên (nội dung là ciphertext, server không soi
        // được) — chỉ giữ lại người thật sự ở trong phòng, không thông báo
        // người ngoài phòng.
        let members: Vec<Uuid> =
            sqlx::query_scalar("select user_id from chat_room_members where room_id = $1")
                .bind(room.id)
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
        explicit_mentions
            .into_iter()
            .filter(|uid| members.contains(uid))
            .collect()
    } else {
        let candidates = mention_candidates(&body);
        let lower: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();
        if lower.is_empty() {
            vec![]
        } else {
            sqlx::query_scalar(
                "select id from users
                 where is_active and lower(username) = any($1)
                 order by username",
            )
            .bind(&lower)
            .fetch_all(&state.pool)
            .await?
        }
    };

    let (id, created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        "insert into chat_messages (room_id, author_id, body, body_enc, iv, file_ids, mentions)
         values ($1, $2, $3, $4, $5, $6, $7)
         returning id, created_at",
    )
    .bind(room.id)
    .bind(author)
    .bind(if enc { "" } else { &body })
    .bind(&body_enc)
    .bind(&iv)
    .bind(&file_ids)
    .bind(&mention_ids)
    .fetch_one(&state.pool)
    .await?;
    sqlx::query("update chat_rooms set last_message_at = $2 where id = $1")
        .bind(room.id)
        .bind(created_at)
        .execute(&state.pool)
        .await?;

    // Thông báo cho người được nhắc (bỏ tác giả) — cùng bảng notifications
    // của bình luận để badge / email / push sau này dùng một nguồn.
    let link = format!("/app/chat/rooms/{}", room.id);
    let mention_preview: String = if enc {
        String::new() // không để lộ gì qua kênh thông báo
    } else {
        body.chars().take(160).collect()
    };
    for uid in &mention_ids {
        if *uid == author {
            continue;
        }
        let notif_body = if enc {
            format!("@{author_name} nhắc bạn trong phòng chat riêng tư")
        } else {
            format!("@{author_name} nhắc bạn trong chat: {mention_preview}")
        };
        sqlx::query(
            "insert into notifications (user_id, kind, body, link)
             values ($1, 'chat_mention', $2, $3)",
        )
        .bind(uid)
        .bind(&notif_body)
        .bind(&link)
        .execute(&state.pool)
        .await?;
    }

    // G17 — rule theo mention trong chat: payload chỉ mang room / tác giả /
    // người được nhắc, không có nội dung (phòng riêng tư là ciphertext).
    crate::automation::enqueue_mention(
        state,
        serde_json::json!({
            "event": "chat.mention",
            "room_id": room.id,
            "author_id": author,
            "author": author_name,
            "mentioned": mention_ids,
            "link": link,
            "e2ee": enc,
            "at": created_at.to_rfc3339(),
        }),
    )
    .await;

    state
        .hub
        .publish_chat(room.id, "created", id, author, author_name);

    Ok(MessageRow {
        id,
        room_id: room.id,
        author_id: author,
        body: if enc { String::new() } else { body.clone() },
        body_enc,
        iv,
        file_ids,
        mentions: mention_ids,
        created_at,
        edited_at: None,
        deleted_at: None,
    })
}

/// Lấy một tin nhắn theo id (kèm quyền đọc phòng do caller kiểm tra).
pub async fn get_message(pool: &PgPool, message_id: Uuid) -> Result<Option<MessageRow>, AppError> {
    let row: Option<MessageRow> = sqlx::query_as(
        "select id, room_id, author_id, body, body_enc, iv, file_ids, mentions,
                created_at, edited_at, deleted_at
         from chat_messages where id = $1",
    )
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Sửa tin nhắn: chỉ tác giả, trong vòng 5 phút. Phòng thường thay plaintext;
/// phòng riêng tư client gửi lại ciphertext mới.
pub async fn edit_message(
    state: &AppState,
    room: &RoomRow,
    message: &MessageRow,
    editor: Uuid,
    editor_name: &str,
    content: &MessageContent,
) -> Result<MessageRow, AppError> {
    if message.room_id != room.id {
        return Err(AppError(anyhow::anyhow!("tin nhắn không thuộc phòng này")));
    }
    if message.author_id != editor {
        return Err(AppError(anyhow::anyhow!(
            "chỉ người gửi mới sửa được tin nhắn"
        )));
    }
    if message.deleted_at.is_some() {
        return Err(AppError(anyhow::anyhow!("tin nhắn đã xoá")));
    }
    if !edit_allowed(message.created_at, Utc::now()) {
        return Err(AppError(anyhow::anyhow!(
            "chỉ sửa được tin nhắn trong vòng 5 phút"
        )));
    }
    let enc = room.e2ee_space.is_some();
    if !enc && content.body.is_empty() {
        return Err(AppError(anyhow::anyhow!("nội dung không được để trống")));
    }
    if enc && content.body.is_empty() && content.body_enc.is_none() {
        return Err(AppError(anyhow::anyhow!(
            "phòng riêng tư cần nội dung đã mã hoá"
        )));
    }
    let (body, body_enc, iv) = validate_content(content, enc)?;

    let row: MessageRow = sqlx::query_as(
        "update chat_messages
         set body = $3, body_enc = $4, iv = $5, edited_at = now()
         where id = $1 and author_id = $2 and room_id = $6 and deleted_at is null
         returning id, room_id, author_id, body, body_enc, iv, file_ids, mentions,
                   created_at, edited_at, deleted_at",
    )
    .bind(message.id)
    .bind(editor)
    .bind(&body)
    .bind(&body_enc)
    .bind(&iv)
    .bind(room.id)
    .fetch_one(&state.pool)
    .await?;

    state
        .hub
        .publish_chat(room.id, "edited", message.id, editor, editor_name);
    Ok(row)
}

/// Xoá mềm tin nhắn: tác giả hoặc manager phòng.
pub async fn delete_message(
    state: &AppState,
    room: &RoomRow,
    message: &MessageRow,
    actor: Uuid,
    actor_name: &str,
) -> Result<(), AppError> {
    if message.room_id != room.id {
        return Err(AppError(anyhow::anyhow!("tin nhắn không thuộc phòng này")));
    }
    if message.author_id != actor && !is_manager(&state.pool, room.id, actor).await? {
        return Err(AppError(anyhow::anyhow!(
            "chỉ người gửi hoặc manager phòng mới xoá được"
        )));
    }
    sqlx::query(
        "update chat_messages set deleted_at = now()
         where id = $1 and room_id = $2 and deleted_at is null",
    )
    .bind(message.id)
    .bind(room.id)
    .execute(&state.pool)
    .await?;
    state
        .hub
        .publish_chat(room.id, "deleted", message.id, actor, actor_name);
    Ok(())
}

/// Lịch sử tin nhắn theo khối: mới nhất trước, con trỏ là (created_at, id)
/// của tin cũ nhất đang hiển thị để tiếp tục ngược lên. Kết quả trả theo
/// thứ tự thời gian tăng dần (hiển thị xuôi dòng chat).
pub async fn list_messages(
    pool: &PgPool,
    room_id: Uuid,
    before: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<(Vec<MessageRow>, Option<(DateTime<Utc>, Uuid)>), AppError> {
    let mut rows: Vec<MessageRow> = sqlx::query_as(
        "select m.id, m.room_id, m.author_id, m.body, m.body_enc, m.iv,
                m.file_ids, m.mentions, m.created_at, m.edited_at, m.deleted_at
         from chat_messages m
         where m.room_id = $1
           and ($2::timestamptz is null or (m.created_at, m.id) < ($2::timestamptz, $3::uuid))
         order by m.created_at desc, m.id desc
         limit $4",
    )
    .bind(room_id)
    .bind(before.map(|b| b.0))
    .bind(before.map(|b| b.1))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let next = if rows.len() as i64 == limit {
        rows.last().map(|r| (r.created_at, r.id))
    } else {
        None
    };
    rows.reverse();
    Ok((rows, next))
}

/// Đánh dấu đã xem tới hiện tại — dùng khi mở phòng và khi có tin mới đang xem.
pub async fn mark_read(pool: &PgPool, room_id: Uuid, user: Uuid) -> Result<(), AppError> {
    sqlx::query(
        "update chat_room_members set last_read_at = now()
         where room_id = $1 and user_id = $2",
    )
    .bind(room_id)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

/// Tổng tin chưa đọc mọi phòng — cho badge chat trên thanh ứng dụng.
/// Phòng đã tham gia: mọi tin sau mốc đã đọc. Kênh gắn base: đúng model
/// "kênh nhìn thấy như base" — kênh luôn có base_id, người dùng của hệ thống
/// thấy kênh kể cả chưa từng mở (chưa có membership) nên tin chưa đọc vẫn
/// đếm; mở kênh lần đầu ghi membership + mốc đã đọc thì badge về 0.
pub async fn total_unread(pool: &PgPool, user: Uuid) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar(
        "select count(*)
         from chat_messages m
         join chat_rooms r on r.id = m.room_id
         left join chat_room_members mm on mm.room_id = r.id and mm.user_id = $1
         where m.deleted_at is null
           and m.author_id <> $1
           and m.created_at > coalesce(mm.last_read_at, timestamp '2000-01-01')
           and (mm.user_id is not null or (
               r.kind = 'channel' and r.base_id is not null and exists (
                   select 1 from bases b
                   where b.id = r.base_id and (
                       b.owner_id = $1
                       or exists (select 1 from user_roles ur
                                  where ur.user_id = $1 and ur.base_id = b.id)
                       or exists (select 1 from role_permissions rp
                                  join user_roles ur2 on ur2.role_id = rp.role_id
                                  join permissions p on p.id = rp.permission_id
                                  where ur2.user_id = $1 and ur2.base_id is null
                                    and p.key = 'base.admin')
                   )
               )
           ))",
    )
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// Tìm kiếm tin nhắn bằng FTS của PostgreSQL. Lọc quyền ngay trong WHERE:
/// chỉ phòng người dùng là thành viên hoặc kênh base công khai; tin đã xoá,
/// tin phòng riêng tư (không đánh chỉ mục) không bao giờ quay về.
pub async fn search_messages(pool: &PgPool, user: Uuid, q: &str) -> Result<Vec<ChatHit>, AppError> {
    let q = q.trim();
    if q.chars().count() < 2 {
        return Ok(vec![]);
    }
    let rows: Vec<SearchRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select m.id, m.room_id, m.body, r.kind, r.name, r.e2ee_space, m.created_at
             from chat_messages m
             join chat_rooms r on r.id = m.room_id
             where m.deleted_at is null
               and m.body_enc is null
               and m.body <> ''
               and (m.body_tsv @@ websearch_to_tsquery('simple', $2)
                    or {folded_body} like {folded_q})
               and (
                   exists (select 1 from chat_room_members mm
                           where mm.room_id = r.id and mm.user_id = $1)
                   or r.kind = 'channel'
               )
             order by m.created_at desc
             limit $3",
        folded_body = crate::search::fold_sql("m.body"),
        folded_q = crate::search::fold_sql("$4"),
    )))
    .bind(user)
    .bind(q)
    .bind(SEARCH_LIMIT)
    .bind(crate::search::like_pattern(q))
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    // Tên phòng hiển thị: 1-1 lấy tên đối phương, kênh ghép tên base.
    let room_ids: Vec<Uuid> = rows.iter().map(|r| r.1).collect();
    let names: Vec<(Uuid, String)> = sqlx::query_as(
        "select mm.room_id, coalesce(nullif(u.display_name, ''), u.username) as name
         from chat_room_members mm join users u on u.id = mm.user_id
         where mm.user_id <> $1 and mm.room_id = any($2)",
    )
    .bind(user)
    .bind(&room_ids)
    .fetch_all(pool)
    .await?;
    let out = rows
        .into_iter()
        .map(
            |(_message_id, room_id, body, kind, name, _e2ee, created_at)| {
                let room = match kind.as_str() {
                    "direct" => names
                        .iter()
                        .find(|(rid, _)| *rid == room_id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "1-1".to_owned()),
                    "channel" => format!("#{name}"),
                    _ => name,
                };
                ChatHit {
                    room_id,
                    room,
                    snippet: preview_of(&body),
                    created_at,
                }
            },
        )
        .collect();
    Ok(out)
}

// ---------- E2EE ----------

/// Thiết bị công khai còn sống và đã xác minh của các thành viên phòng:
/// manager bọc DEK phòng riêng tư cho từng thiết bị này (G13).
pub async fn member_devices(pool: &PgPool, room_id: Uuid) -> Result<Vec<DevicePub>, AppError> {
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "select d.id, d.user_id, d.public_jwk::text
         from e2ee_devices d
         join chat_room_members mm on mm.user_id = d.user_id and mm.room_id = $1
         where d.revoked_at is null and d.verified_at is not null
         order by d.created_at",
    )
    .bind(room_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(device_id, user_id, public_jwk)| DevicePub {
            device_id,
            user_id,
            public_jwk,
        })
        .collect())
}

// ---------- test ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_key_đối_xứng() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_eq!(direct_key(a, b), direct_key(b, a));
        // Khoá luôn sắp uuid nhỏ đứng trước, nối bằng '|'.
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        assert_eq!(direct_key(a, b), format!("{lo}|{hi}"));
        assert_eq!(direct_key(a, a), format!("{a}|{a}"));
    }

    #[test]
    fn edit_window_5_phút() {
        let now = Utc::now();
        let t = |secs: i64| now - chrono::Duration::seconds(secs);
        assert!(edit_allowed(t(299), now), "4:59 — còn sửa được");
        assert!(!edit_allowed(t(301), now), "5:01 — hết cửa sửa");
        assert!(
            !edit_allowed(now + chrono::Duration::seconds(5), now),
            "tương lai không tính"
        );
    }

    #[test]
    fn push_payload_của_sự_kiện_chat_đủ_trường_g17() {
        // Hình thái payload nằm trong realtime.rs (publish_chat) — đây kiểm
        // trạng thái tương đương: sự kiện SSE mang đúng định dạng push.
        let hub = crate::realtime::Hub::default();
        let room = Uuid::new_v4();
        let msg = Uuid::new_v4();
        let (uid, uname, dname) = (Uuid::new_v4(), "an".to_owned(), "An".to_owned());
        let (_, mut rx) = hub
            .join_chat(room, uid, &uname, &dname)
            .expect("phòng chưa chật");
        while rx.try_recv().is_ok() {}
        hub.publish_chat(room, "created", msg, uid, "an");
        let ev = rx.try_recv().expect("có sự kiện message");
        let v: serde_json::Value = serde_json::from_str(&ev.data).unwrap();
        assert_eq!(v["event"], "chat.message");
        assert_eq!(v["kind"], "created");
        assert_eq!(v["room_id"], serde_json::json!(room));
        assert_eq!(v["message_id"], serde_json::json!(msg));
        assert_eq!(v["actor"], "an");
        assert!(v["at"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn preview_cắt_80_ký_tự_không_bắt_nửa_chữ() {
        let long = "x".repeat(200);
        assert_eq!(preview_of(&long).chars().count(), 80);
        let viet = "ộ".repeat(100);
        assert_eq!(preview_of(&viet).chars().count(), 80);
        assert_eq!(preview_of("  chào  "), "chào");
    }
}
