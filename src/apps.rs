//! G9 — lõi nghiệp vụ của ba ứng dụng kèm theo: Notes, Calendar, Photos.
//!
//! Cả ba dựng trên nền đã có: `users` của G1, kho `files` + worker thumbnail
//! của G5, và pattern link chia sẻ theo hash token (một link một hàng trong
//! bảng `*_shares`, hết hạn theo ngày, thu hồi tức thì).
//! Web UI (web_apps.rs) và REST API (api_apps.rs) đều gọi tầng này —
//! không handler nào tự viết SQL nghiệp vụ rời rạc.

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::token_hash;
use crate::auth::{audit, new_session_token};
use crate::error::AppError;
use serde_json::json;

// ---------- Notes ----------

#[derive(Debug, sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct NoteRow {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Tag hợp lệ: 1–32 ký tự, không chứa khoảng trắng; chuẩn hoá bỏ # đầu.
pub fn normalize_tag(raw: &str) -> Option<String> {
    let t = raw.trim().trim_start_matches('#');
    if t.is_empty() || t.chars().count() > 32 || t.chars().any(char::is_whitespace) {
        return None;
    }
    Some(t.to_owned())
}

/// Tách chuỗi tag từ form: phân cách bằng dấu phẩy, bỏ trùng lặp.
pub fn parse_tags(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(',') {
        if let Some(t) = normalize_tag(part) {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

pub async fn note_of(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<NoteRow>, String> {
    sqlx::query_as::<_, NoteRow>(
        "select id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at
         from notes where id = $1 and owner_id = $2 and deleted_at is null",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("lỗi tra cứu ghi chú: {e}"))
}

pub async fn list_notes(
    pool: &PgPool,
    owner: Uuid,
    query: Option<&str>,
    tag: Option<&str>,
) -> Result<Vec<NoteRow>, AppError> {
    let sql = "select id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at
        from notes
        where owner_id = $1 and deleted_at is null
          and ($2::text is null or title ilike '%' || $2 || '%' or body_tsv @@ websearch_to_tsquery('simple', $4))
          and ($3::text is null or $3 = any(tags))
        order by pinned desc, updated_at desc
        limit 200";
    let rows = sqlx::query_as::<_, NoteRow>(sql)
        .bind(owner)
        .bind(
            query
                .filter(|q| !q.trim().is_empty())
                .map(|q| crate::search::escape_like(q.trim())),
        )
        .bind(tag.filter(|t| !t.trim().is_empty()))
        .bind(query.filter(|q| !q.trim().is_empty()).map(|q| q.trim()))
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
pub async fn create_note(
    pool: &PgPool,
    owner: Uuid,
    title: &str,
    body: &str,
    tags: Vec<String>,
    pinned: bool,
    ip: Option<&str>,
) -> Result<NoteRow, String> {
    let title: String = title.trim().chars().take(300).collect();
    if title.is_empty() {
        return Err("tiêu đề không được để trống".into());
    }
    let body: String = body.chars().take(200_000).collect();
    if body.trim().is_empty() {
        return Err("nội dung không được để trống".into());
    }
    let row = sqlx::query_as::<_, NoteRow>(
        "insert into notes (owner_id, title, body, tags, pinned)
         values ($1, $2, $3, $4, $5)
         returning id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at",
    )
    .bind(owner)
    .bind(&title)
    .bind(&body)
    .bind(&tags)
    .bind(pinned)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tạo ghi chú: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "note.created",
        &title,
        json!({ "note_id": row.id, "tags": tags }),
        ip,
    )
    .await;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_note(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    title: &str,
    body: &str,
    tags: Vec<String>,
    pinned: bool,
    ip: Option<&str>,
) -> Result<NoteRow, String> {
    let existing = note_of(pool, owner, id)
        .await?
        .ok_or("ghi chú không tồn tại hoặc đã bị xoá")?;
    let title: String = title.trim().chars().take(300).collect();
    if title.is_empty() {
        return Err("tiêu đề không được để trống".into());
    }
    let body: String = body.chars().take(200_000).collect();
    if body.trim().is_empty() {
        return Err("nội dung không được để trống".into());
    }
    let row = sqlx::query_as::<_, NoteRow>(
        "update notes set title = $3, body = $4, tags = $5, pinned = $6, updated_at = now()
         where id = $1 and owner_id = $2 and deleted_at is null
         returning id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at",
    )
    .bind(id)
    .bind(owner)
    .bind(&title)
    .bind(&body)
    .bind(&tags)
    .bind(pinned)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi cập nhật ghi chú: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "note.updated",
        &existing.title,
        json!({ "note_id": id, "was_pinned": existing.pinned, "now_pinned": pinned }),
        ip,
    )
    .await;
    Ok(row)
}

/// Xoá mềm ghi chú (thùng rác) — phục hồi được.
pub async fn trash_note(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query("update notes set deleted_at = now() where id = $1 and owner_id = $2 and deleted_at is null")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi xoá ghi chú: {e}"))?
        .rows_affected();
    if n == 0 {
        return Err("ghi chú không tồn tại hoặc đã ở thùng rác".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "note.trashed",
        "",
        json!({ "note_id": id }),
        ip,
    )
    .await;
    Ok(())
}

pub async fn restore_note(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query("update notes set deleted_at = null where id = $1 and owner_id = $2 and deleted_at is not null")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi khôi phục ghi chú: {e}"))?
        .rows_affected();
    if n == 0 {
        return Err("ghi chú không ở trong thùng rác".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "note.restored",
        "",
        json!({ "note_id": id }),
        ip,
    )
    .await;
    Ok(())
}

pub async fn purged_notes_list(pool: &PgPool, owner: Uuid) -> Result<Vec<NoteRow>, AppError> {
    let rows = sqlx::query_as::<_, NoteRow>(
        "select id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at
         from notes where owner_id = $1 and deleted_at is not null order by deleted_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Tạo link chia sẻ ghi chú; trả về token thô để hiện đúng một lần.
pub async fn share_note(
    pool: &PgPool,
    owner: Uuid,
    note_id: Uuid,
    days: Option<i64>,
    ip: Option<&str>,
) -> Result<String, String> {
    note_of(pool, owner, note_id)
        .await?
        .ok_or("ghi chú không tồn tại hoặc đã bị xoá")?;
    let token = new_session_token();
    let expires = crate::files::share_expiry(days);
    sqlx::query("insert into note_shares (note_id, token_hash, created_by, expires_at) values ($1, $2, $3, $4)")
        .bind(note_id)
        .bind(token_hash(&token))
        .bind(owner)
        .bind(expires)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi chia sẻ ghi chú: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "note.shared",
        "",
        json!({ "note_id": note_id, "expires_at": expires }),
        ip,
    )
    .await;
    Ok(token)
}

/// Tra cứu link công khai của ghi chú: còn hạn, chưa thu hồi, ghi chú còn sống.
pub async fn resolve_note_share(pool: &PgPool, raw: &str) -> Option<NoteRow> {
    let note_id: (Uuid,) = sqlx::query_as(
        "select note_id from note_shares
         where token_hash = $1 and revoked_at is null
           and (expires_at is null or expires_at > now())",
    )
    .bind(token_hash(raw))
    .fetch_optional(pool)
    .await
    .ok()??;
    sqlx::query_as::<_, NoteRow>(
        "select id, owner_id, title, body, tags, pinned, deleted_at, created_at, updated_at
         from notes where id = $1 and deleted_at is null",
    )
    .bind(note_id.0)
    .fetch_optional(pool)
    .await
    .ok()?
}

pub async fn revoke_note_share(
    pool: &PgPool,
    owner: Uuid,
    note_id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query(
        "update note_shares s set revoked_at = now()
         from notes n
         where s.note_id = $1 and n.id = s.note_id and n.owner_id = $2 and s.revoked_at is null",
    )
    .bind(note_id)
    .bind(owner)
    .execute(pool)
    .await
    .map_err(|e| format!("lỗi thu hồi link ghi chú: {e}"))?
    .rows_affected();
    if n == 0 {
        return Err("link chia sẻ không tồn tại hoặc đã thu hồi".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "note.unshared",
        "",
        json!({ "note_id": note_id }),
        ip,
    )
    .await;
    Ok(())
}

// ---------- Calendar ----------

#[derive(Debug, sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct EventRow {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: String,
    pub body: String,
    pub location: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub all_day: bool,
    pub rrule: String,
    pub ical_uid: Option<String>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Chu kỳ lặp hợp lệ — giữ nhỏ như thiết kế "lặp lại cơ bản" của lộ trình.
pub const RRULES: &[&str] = &["NONE", "DAILY", "WEEKLY", "MONTHLY"];

pub fn valid_rrule(r: &str) -> bool {
    RRULES.contains(&r)
}

/// Lặp một mốc thời gian theo chu kỳ; MONTHLY giữ cùng ngày trong tháng,
/// bỏ các tháng không có ngày đó (29/2 → không lặp trong tháng ngắn).
fn advance(t: DateTime<Utc>, rrule: &str, i: i32) -> Option<DateTime<Utc>> {
    match rrule {
        "DAILY" => Some(t + Duration::days(i as i64)),
        "WEEKLY" => Some(t + Duration::weeks(i as i64)),
        "MONTHLY" => {
            let day = t.day();
            let month0 = t.month0() as i32 + i;
            let year = t.year() + month0.div_euclid(12);
            let m = month0.rem_euclid(12) as u32 + 1;
            let last_day = {
                let next = Utc
                    .with_ymd_and_hms(
                        if m == 12 { year + 1 } else { year },
                        if m == 12 { 1 } else { m + 1 },
                        1,
                        0,
                        0,
                        0,
                    )
                    .single()?
                    .date_naive();
                let first = Utc
                    .with_ymd_and_hms(year, m, 1, 0, 0, 0)
                    .single()?
                    .date_naive();
                (next - first).num_days() as u32
            };
            if day > last_day {
                return None;
            }
            Utc.with_ymd_and_hms(year, m, day, t.hour(), t.minute(), t.second())
                .single()
        }
        _ => None,
    }
}

/// Mở rộng sự kiện lặp lại thành các phiên bản rơi trong khoảng [from, to].
/// Chỉ materialise những phiên bản cần hiển thị / xuất iCal — nguồn vẫn là một hàng.
pub fn expand_occurrences(
    e: &EventRow,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut out = vec![];
    if e.rrule == "NONE" {
        if e.ends_at >= from && e.starts_at <= to {
            out.push((e.starts_at, e.ends_at));
        }
        return out;
    }
    // 2.11: khoảng lặp cần tính từ starts_at VỀ from, không phải độ dài
    // cửa sổ hiển thị — sự kiện DAILY tạo 60 ngày trước cần i≈60 trong khi
    // cửa sổ 30 ngày chỉ cho max_i≈34 (sự kiện "biến mất" khỏi lịch).
    // Đệm 1 chu kỳ mỗi phía cho múi giờ / ranh giới tháng.
    let step_days = match e.rrule.as_str() {
        "DAILY" => 1,
        "WEEKLY" => 7,
        _ => 31,
    };
    let back_steps = ((from - e.starts_at).num_days().max(0) / step_days).saturating_add(2) as i32;
    let fwd_steps = ((to - e.starts_at).num_days().max(0) / step_days).saturating_add(2) as i32;
    for i in -back_steps..=fwd_steps {
        if let Some(start) = advance(e.starts_at, &e.rrule, i) {
            let end = advance(e.ends_at, &e.rrule, i).unwrap_or(start);
            if start >= from && start <= to {
                out.push((start, end));
            }
        }
    }
    out.sort_by_key(|(s, _)| *s);
    out
}

pub async fn list_events_in(
    pool: &PgPool,
    owner: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<(EventRow, Vec<(DateTime<Utc>, DateTime<Utc>)>)>, AppError> {
    // lấy rộng hơn khoảng hiển thị một chút để lặp lại rơi sát mép vẫn có mặt.
    let wide_from = from - Duration::days(60);
    let wide_to = to + Duration::days(60);
    let rows = sqlx::query_as::<_, EventRow>(
        "select id, owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid, deleted_at, created_at, updated_at
         from calendar_events
         where owner_id = $1 and deleted_at is null
           and starts_at <= $3
           and (ends_at >= $2 or (rrule is not null and rrule <> ''))
         order by starts_at",
    )
    .bind(owner)
    .bind(wide_from)
    .bind(wide_to)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|e| {
            let occ = expand_occurrences(&e, from, to);
            (e, occ)
        })
        .filter(|(_, occ)| !occ.is_empty())
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub async fn create_event(
    pool: &PgPool,
    owner: Uuid,
    title: &str,
    body: &str,
    location: &str,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    all_day: bool,
    rrule: &str,
    ip: Option<&str>,
) -> Result<EventRow, String> {
    let title: String = title.trim().chars().take(300).collect();
    if title.is_empty() {
        return Err("tiêu đề sự kiện không được để trống".into());
    }
    if ends_at < starts_at {
        return Err("thời gian kết thúc phải sau khi bắt đầu".into());
    }
    if !valid_rrule(rrule) {
        return Err(format!("chu kỳ lặp không hợp lệ: {rrule}"));
    }
    let row = sqlx::query_as::<_, EventRow>(
        "insert into calendar_events (owner_id, title, body, location, starts_at, ends_at, all_day, rrule)
         values ($1, $2, $3, $4, $5, $6, $7, $8)
         returning id, owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid, deleted_at, created_at, updated_at",
    )
    .bind(owner)
    .bind(&title)
    .bind(body.trim().chars().take(20_000).collect::<String>())
    .bind(location.trim().chars().take(300).collect::<String>())
    .bind(starts_at)
    .bind(ends_at)
    .bind(all_day)
    .bind(rrule)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tạo sự kiện: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "event.created",
        &title,
        json!({ "event_id": row.id, "starts_at": starts_at, "rrule": rrule }),
        ip,
    )
    .await;
    Ok(row)
}

pub async fn event_of(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<EventRow>, String> {
    sqlx::query_as::<_, EventRow>(
        "select id, owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid, deleted_at, created_at, updated_at
         from calendar_events where id = $1 and owner_id = $2 and deleted_at is null",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("lỗi tra cứu sự kiện: {e}"))
}

#[allow(clippy::too_many_arguments)]
pub async fn update_event(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    title: &str,
    body: &str,
    location: &str,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    all_day: bool,
    rrule: &str,
    ip: Option<&str>,
) -> Result<EventRow, String> {
    event_of(pool, owner, id)
        .await?
        .ok_or("sự kiện không tồn tại hoặc đã bị xoá")?;
    let title: String = title.trim().chars().take(300).collect();
    if title.is_empty() {
        return Err("tiêu đề sự kiện không được để trống".into());
    }
    if ends_at < starts_at {
        return Err("thời gian kết thúc phải sau khi bắt đầu".into());
    }
    if !valid_rrule(rrule) {
        return Err(format!("chu kỳ lặp không hợp lệ: {rrule}"));
    }
    let row = sqlx::query_as::<_, EventRow>(
        "update calendar_events set title = $3, body = $4, location = $5, starts_at = $6,
                ends_at = $7, all_day = $8, rrule = $9, updated_at = now()
         where id = $1 and owner_id = $2 and deleted_at is null
         returning id, owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid, deleted_at, created_at, updated_at",
    )
    .bind(id)
    .bind(owner)
    .bind(&title)
    .bind(body.trim().chars().take(20_000).collect::<String>())
    .bind(location.trim().chars().take(300).collect::<String>())
    .bind(starts_at)
    .bind(ends_at)
    .bind(all_day)
    .bind(rrule)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi cập nhật sự kiện: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "event.updated",
        &title,
        json!({ "event_id": id, "rrule": rrule }),
        ip,
    )
    .await;
    Ok(row)
}

pub async fn trash_event(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query("update calendar_events set deleted_at = now() where id = $1 and owner_id = $2 and deleted_at is null")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi xoá sự kiện: {e}"))?
        .rows_affected();
    if n == 0 {
        return Err("sự kiện không tồn tại hoặc đã bị xoá".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "event.trashed",
        "",
        json!({ "event_id": id }),
        ip,
    )
    .await;
    Ok(())
}

/// Khách mời qua link: người nhận mở link xem được sự kiện (chỉ đọc).
pub async fn share_event(
    pool: &PgPool,
    owner: Uuid,
    event_id: Uuid,
    days: Option<i64>,
    ip: Option<&str>,
) -> Result<String, String> {
    event_of(pool, owner, event_id)
        .await?
        .ok_or("sự kiện không tồn tại")?;
    let token = new_session_token();
    let expires = crate::files::share_expiry(days);
    sqlx::query("insert into event_shares (event_id, token_hash, created_by, expires_at) values ($1, $2, $3, $4)")
        .bind(event_id)
        .bind(token_hash(&token))
        .bind(owner)
        .bind(expires)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi chia sẻ sự kiện: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "event.shared",
        "",
        json!({ "event_id": event_id, "expires_at": expires }),
        ip,
    )
    .await;
    Ok(token)
}

pub async fn resolve_event_share(pool: &PgPool, raw: &str) -> Option<EventRow> {
    let event_id: (Uuid,) = sqlx::query_as(
        "select event_id from event_shares
         where token_hash = $1 and revoked_at is null
           and (expires_at is null or expires_at > now())",
    )
    .bind(token_hash(raw))
    .fetch_optional(pool)
    .await
    .ok()??;
    sqlx::query_as::<_, EventRow>(
        "select id, owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid, deleted_at, created_at, updated_at
         from calendar_events where id = $1 and deleted_at is null",
    )
    .bind(event_id.0)
    .fetch_optional(pool)
    .await
    .ok()?
}

// ---------- Photos ----------

#[derive(Debug, sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct AlbumRow {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub cover_file_id: Option<Uuid>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Worker quét ảnh: lấy các tệp là ảnh còn sống chưa được đánh chỉ mục,
/// tối đa `limit` tệp một vòng quét.
pub async fn photos_to_index(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<crate::files::FileRow>, AppError> {
    let rows = sqlx::query_as::<_, crate::files::FileRow>(
        "select f.id, f.folder_id, f.name, f.owner_id, f.current_version, f.size, f.checksum,
                f.content_type, f.deleted_at, f.deleted_by, f.created_at, f.updated_at,
                f.e2ee_space, f.e2ee_name_enc
         from files f
         left join photo_index p on p.file_id = f.id
         where p.file_id is null and f.deleted_at is null and f.e2ee_space is null
           and f.content_type like 'image/%'
         order by f.created_at
         limit $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Đưa một tệp ảnh vào thư viện của chủ nó; trả về số dòng mới
/// (0 = đã có từ trước, không đụng).
pub async fn index_photo(pool: &PgPool, file_id: Uuid, owner_id: Uuid) -> Result<u64, AppError> {
    let n = sqlx::query(
        "insert into photo_index (file_id, owner_id) values ($1, $2)
         on conflict (file_id) do nothing",
    )
    .bind(file_id)
    .bind(owner_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n)
}

/// Ảnh trong thư viện "Tất cả ảnh" của một người: mới nhất trước.
pub async fn library_photos(
    pool: &PgPool,
    owner: Uuid,
) -> Result<Vec<crate::files::FileRow>, AppError> {
    library_photos_limited(pool, owner, 500).await
}

/// V2-64: ảnh thư viện có phân trang — trước đây cắt cứng 500 khiến ảnh cũ
/// "biến mất" khỏi Tất cả ảnh và không thể gom vào album. limit nhỏ cho
/// trang mặc định, trần lớn khi người dùng bấm "xem thêm".
pub async fn library_photos_limited(
    pool: &PgPool,
    owner: Uuid,
    limit: i64,
) -> Result<Vec<crate::files::FileRow>, AppError> {
    let rows = sqlx::query_as::<_, crate::files::FileRow>(
        "select f.id, f.folder_id, f.name, f.owner_id, f.current_version, f.size, f.checksum,
                f.content_type, f.deleted_at, f.deleted_by, f.created_at, f.updated_at,
                f.e2ee_space, f.e2ee_name_enc
         from photo_index p
         join files f on f.id = p.file_id
         where p.owner_id = $1 and f.deleted_at is null
         order by p.indexed_at desc
         limit $2",
    )
    .bind(owner)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_album(
    pool: &PgPool,
    owner: Uuid,
    name: &str,
    ip: Option<&str>,
) -> Result<AlbumRow, String> {
    let name: String = name.trim().chars().take(180).collect();
    if name.is_empty() {
        return Err("tên album không được để trống".into());
    }
    let row = sqlx::query_as::<_, AlbumRow>(
        "insert into photo_albums (owner_id, name) values ($1, $2)
         returning id, owner_id, name, cover_file_id, deleted_at, created_at, updated_at",
    )
    .bind(owner)
    .bind(&name)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        if e.to_string().contains("photo_albums_unique_name") {
            "bạn đã có album trùng tên này".to_owned()
        } else {
            format!("lỗi tạo album: {e}")
        }
    })?;
    let _ = audit(
        pool,
        Some(owner),
        "album.created",
        &name,
        json!({ "album_id": row.id }),
        ip,
    )
    .await;
    Ok(row)
}

async fn album_of(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<AlbumRow>, String> {
    sqlx::query_as::<_, AlbumRow>(
        "select id, owner_id, name, cover_file_id, deleted_at, created_at, updated_at
         from photo_albums where id = $1 and owner_id = $2 and deleted_at is null",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("lỗi tra cứu album: {e}"))
}

pub async fn rename_album(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    name: &str,
    ip: Option<&str>,
) -> Result<(), String> {
    let name: String = name.trim().chars().take(180).collect();
    if name.is_empty() {
        return Err("tên album không được để trống".into());
    }
    let n = sqlx::query("update photo_albums set name = $3, updated_at = now() where id = $1 and owner_id = $2 and deleted_at is null")
        .bind(id)
        .bind(owner)
        .bind(&name)
        .execute(pool)
        .await
        .map_err(|e| {
            if e.to_string().contains("photo_albums_unique_name") {
                "bạn đã có album trùng tên này".to_owned()
            } else {
                format!("lỗi đổi tên album: {e}")
            }
        })?
        .rows_affected();
    if n == 0 {
        return Err("album không tồn tại".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "album.renamed",
        &name,
        json!({ "album_id": id }),
        ip,
    )
    .await;
    Ok(())
}

/// Xoá album (thùng rác): ảnh vẫn nằm trong kho tệp và thư viện chung.
/// V2-58: khôi phục album đang ở thùng rác — xoá mềm album trước đây là
/// vĩnh viễn (không route restore) dù ảnh + liên kết còn sống.
pub async fn restore_album(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query("update photo_albums set deleted_at = null where id = $1 and owner_id = $2 and deleted_at is not null")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi khôi phục album: {e}"))?
        .rows_affected();
    if n == 0 {
        return Err("album không ở thùng rác (hoặc không tồn tại)".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "album.restored",
        "",
        json!({ "album_id": id }),
        ip,
    )
    .await;
    Ok(())
}

pub async fn trash_album(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query("update photo_albums set deleted_at = now() where id = $1 and owner_id = $2 and deleted_at is null")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi xoá album: {e}"))?
        .rows_affected();
    if n == 0 {
        return Err("album không tồn tại".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "album.trashed",
        "",
        json!({ "album_id": id }),
        ip,
    )
    .await;
    Ok(())
}

/// Thêm / bỏ ảnh vào album; chỉ cho ảnh của đúng chủ album và đã được đánh chỉ mục.
pub async fn album_toggle_photo(
    pool: &PgPool,
    owner: Uuid,
    album_id: Uuid,
    file_id: Uuid,
    add: bool,
    ip: Option<&str>,
) -> Result<(), String> {
    album_of(pool, owner, album_id)
        .await?
        .ok_or("album không tồn tại")?;
    let owns = sqlx::query_scalar::<_, i64>(
        "select count(*) from photo_index p join files f on f.id = p.file_id
         where p.file_id = $1 and p.owner_id = $2 and f.deleted_at is null",
    )
    .bind(file_id)
    .bind(owner)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi kiểm tra ảnh: {e}"))?;
    if owns == 0 {
        return Err("ảnh không thuộc thư viện của bạn".into());
    }
    if add {
        sqlx::query("insert into photo_album_files (album_id, file_id) values ($1, $2) on conflict do nothing")
            .bind(album_id)
            .bind(file_id)
            .execute(pool)
            .await
            .map_err(|e| format!("lỗi thêm ảnh vào album: {e}"))?;
    } else {
        sqlx::query("delete from photo_album_files where album_id = $1 and file_id = $2")
            .bind(album_id)
            .bind(file_id)
            .execute(pool)
            .await
            .map_err(|e| format!("lỗi bỏ ảnh khỏi album: {e}"))?;
    }
    let _ = audit(
        pool,
        Some(owner),
        if add {
            "album.photo_added"
        } else {
            "album.photo_removed"
        },
        "",
        json!({ "album_id": album_id, "file_id": file_id }),
        ip,
    )
    .await;
    Ok(())
}

/// Ảnh của một album, thứ tự thêm vào.
pub async fn album_photos(
    pool: &PgPool,
    owner: Uuid,
    album_id: Uuid,
) -> Result<Vec<crate::files::FileRow>, AppError> {
    let rows = sqlx::query_as::<_, crate::files::FileRow>(
        "select f.id, f.folder_id, f.name, f.owner_id, f.current_version, f.size, f.checksum,
                f.content_type, f.deleted_at, f.deleted_by, f.created_at, f.updated_at,
                f.e2ee_space, f.e2ee_name_enc
         from photo_album_files af
         join files f on f.id = af.file_id
         join photo_albums a on a.id = af.album_id
         where af.album_id = $1 and a.owner_id = $2 and f.deleted_at is null
         order by af.added_at desc",
    )
    .bind(album_id)
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Album đang ở thùng rác (V2-58) — hiển thị kèm nút khôi phục.
pub async fn list_trashed_albums(pool: &PgPool, owner: Uuid) -> Result<Vec<AlbumRow>, AppError> {
    let rows = sqlx::query_as::<_, AlbumRow>(
        "select id, owner_id, name, cover_file_id, deleted_at, created_at, updated_at
         from photo_albums where owner_id = $1 and deleted_at is not null
         order by deleted_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn list_albums(pool: &PgPool, owner: Uuid) -> Result<Vec<AlbumRow>, AppError> {
    let rows = sqlx::query_as::<_, AlbumRow>(
        "select id, owner_id, name, cover_file_id, deleted_at, created_at, updated_at
         from photo_albums where owner_id = $1 and deleted_at is null
         order by updated_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Chia sẻ album chỉ đọc: người nhận mở link xem ảnh, không sửa được.
pub async fn share_album(
    pool: &PgPool,
    owner: Uuid,
    album_id: Uuid,
    days: Option<i64>,
    ip: Option<&str>,
) -> Result<String, String> {
    album_of(pool, owner, album_id)
        .await?
        .ok_or("album không tồn tại")?;
    let token = new_session_token();
    let expires = crate::files::share_expiry(days);
    sqlx::query("insert into album_shares (album_id, token_hash, created_by, expires_at) values ($1, $2, $3, $4)")
        .bind(album_id)
        .bind(token_hash(&token))
        .bind(owner)
        .bind(expires)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi chia sẻ album: {e}"))?;
    let _ = audit(
        pool,
        Some(owner),
        "album.shared",
        "",
        json!({ "album_id": album_id, "expires_at": expires }),
        ip,
    )
    .await;
    Ok(token)
}

pub async fn resolve_album_share(pool: &PgPool, raw: &str) -> Option<AlbumRow> {
    let album_id: (Uuid,) = sqlx::query_as(
        "select album_id from album_shares
         where token_hash = $1 and revoked_at is null
           and (expires_at is null or expires_at > now())",
    )
    .bind(token_hash(raw))
    .fetch_optional(pool)
    .await
    .ok()??;
    sqlx::query_as::<_, AlbumRow>(
        "select id, owner_id, name, cover_file_id, deleted_at, created_at, updated_at
         from photo_albums where id = $1 and deleted_at is null",
    )
    .bind(album_id.0)
    .fetch_optional(pool)
    .await
    .ok()?
}

pub async fn revoke_album_share(
    pool: &PgPool,
    owner: Uuid,
    album_id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query(
        "update album_shares s set revoked_at = now()
         from photo_albums a
         where s.album_id = $1 and a.id = s.album_id and a.owner_id = $2 and s.revoked_at is null",
    )
    .bind(album_id)
    .bind(owner)
    .execute(pool)
    .await
    .map_err(|e| format!("lỗi thu hồi link album: {e}"))?
    .rows_affected();
    if n == 0 {
        return Err("link chia sẻ không tồn tại hoặc đã thu hồi".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "album.unshared",
        "",
        json!({ "album_id": album_id }),
        ip,
    )
    .await;
    Ok(())
}

pub async fn revoke_event_share(
    pool: &PgPool,
    owner: Uuid,
    event_id: Uuid,
    ip: Option<&str>,
) -> Result<(), String> {
    let n = sqlx::query(
        "update event_shares s set revoked_at = now()
         from calendar_events e
         where s.event_id = $1 and e.id = s.event_id and e.owner_id = $2 and s.revoked_at is null",
    )
    .bind(event_id)
    .bind(owner)
    .execute(pool)
    .await
    .map_err(|e| format!("lỗi thu hồi link sự kiện: {e}"))?
    .rows_affected();
    if n == 0 {
        return Err("link chia sẻ không tồn tại hoặc đã thu hồi".into());
    }
    let _ = audit(
        pool,
        Some(owner),
        "event.unshared",
        "",
        json!({ "event_id": event_id }),
        ip,
    )
    .await;
    Ok(())
}

// ---------- iCal (Calendar import / export) ----------

/// Chuyển thời gian UTC sang dạng iCal `YYYYMMDDTHHMMSSZ`.
fn ical_utc(t: &DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// Ngày tất-not-một-ngày (all_day) hiển thị `YYYYMMDD`.
fn ical_date(t: &DateTime<Utc>) -> String {
    t.format("%Y%m%d").to_string()
}

/// Esc chuỗi iCal theo RFC 5545: thoát \ ; , và xuống dòng.
fn ical_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().take(2000) {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Xoá dòng lặp trùng theo UID khi nhập lại cùng một file.
fn ical_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(';') => out.push(';'),
                Some(',') => out.push(','),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Xuất danh sách sự kiện ra văn bản iCal (một VCALENDAR, nhiều VEVENT).
pub fn export_ical(events: &[EventRow]) -> String {
    let mut out = String::from("BEGIN:VCALENDAR\r\n");
    out.push_str("VERSION:2.0\r\n");
    out.push_str("PRODID:-//ZentBase//Calendar//VI\r\n");
    out.push_str("CALSCALE:GREGORIAN\r\n");
    for e in events {
        // sự kiện lặp: xuất bản gốc + RRULE để bên nhận tự mở rộng.
        out.push_str("BEGIN:VEVENT\r\n");
        out.push_str(&format!("UID:zb-{}\r\n", e.id));
        out.push_str(&format!(
            "DTSTAMP:{}\r\n",
            e.updated_at.format("%Y%m%dT%H%M%SZ")
        ));
        if e.all_day {
            out.push_str(&format!(
                "DTSTART;VALUE=DATE:{}\r\n",
                ical_date(&e.starts_at)
            ));
            out.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", ical_date(&e.ends_at)));
        } else {
            out.push_str(&format!("DTSTART:{}\r\n", ical_utc(&e.starts_at)));
            out.push_str(&format!("DTEND:{}\r\n", ical_utc(&e.ends_at)));
        }
        if e.rrule != "NONE" {
            let freq = match e.rrule.as_str() {
                "DAILY" => "DAILY",
                "WEEKLY" => "WEEKLY",
                "MONTHLY" => "MONTHLY",
                _ => "NONE",
            };
            if freq != "NONE" {
                out.push_str(&format!("RRULE:FREQ={freq}\r\n"));
            }
        }
        out.push_str(&format!("SUMMARY:{}\r\n", ical_escape(&e.title)));
        if !e.body.trim().is_empty() {
            out.push_str(&format!("DESCRIPTION:{}\r\n", ical_escape(&e.body)));
        }
        if !e.location.trim().is_empty() {
            out.push_str(&format!("LOCATION:{}\r\n", ical_escape(&e.location)));
        }
        out.push_str("END:VEVENT\r\n");
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}

/// Sự kiện đã phân tích từ iCal, chờ ghi vào DB.
#[derive(Debug, Clone)]
pub struct PendingEvent {
    pub title: String,
    pub body: String,
    pub location: String,
    pub starts: DateTime<Utc>,
    pub ends: DateTime<Utc>,
    pub all_day: bool,
    pub rrule: String,
    pub ical_uid: Option<String>,
}

/// Phân tích văn bản iCal thành các sự kiện + lỗi theo dòng.
/// Thuần logic, không đụng DB — dễ kiểm thử và chạy trong spawn_blocking.
pub fn parse_ical(content: &str) -> (Vec<PendingEvent>, Vec<String>) {
    let mut events = vec![];
    let mut errors = vec![];

    // gộp các dòng bị gập (tiếp theo bắt đầu bằng khoảng trắng).
    let mut unfolded: Vec<String> = vec![];
    for line in content.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = unfolded.last_mut() {
                last.push_str(line.trim_start_matches([' ', '\t']));
                continue;
            }
        }
        unfolded.push(line.trim_end_matches('\r').to_owned());
    }

    let mut in_event = false;
    let mut cur: Vec<(String, String)> = vec![];
    let mut raw: Vec<Vec<(String, String)>> = vec![];
    for line in unfolded {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            in_event = true;
            cur = vec![];
        } else if upper == "END:VEVENT" {
            if in_event {
                raw.push(std::mem::take(&mut cur));
            }
            in_event = false;
        } else if in_event {
            if let Some((name, value)) = line.split_once(':') {
                // V2-59: thuộc tính dạng "DTSTART;TZID=Asia/...:val" — tách
                // tham số khỏi tên để get("DTSTART") còn khớp, và giữ TZID
                // riêng để hiểu giờ là giờ địa phương (theo múi giờ cấu hình
                // vì parser không có bảng Olson riêng).
                let (base, params) = match name.split_once(';') {
                    Some((b, rest)) => (b, rest.to_ascii_uppercase()),
                    None => (name, String::new()),
                };
                cur.push((base.trim().to_ascii_uppercase(), value.to_owned()));
                if !params.is_empty() {
                    cur.push((
                        format!("{}_PARAMS", base.trim().to_ascii_uppercase()),
                        params,
                    ));
                }
            }
        }
    }
    // END:VEVENT thiếu: vẫn cứu sự kiện đang dở nếu có đủ trường.
    if in_event && !cur.is_empty() {
        raw.push(cur);
    }

    for (idx, ev) in raw.iter().enumerate() {
        let get = |k: &str| -> String {
            ev.iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let title = ical_unescape(get("SUMMARY").trim());
        if title.is_empty() {
            errors.push(format!("sự kiện thứ {}: thiếu SUMMARY, bỏ qua", idx + 1));
            continue;
        }
        let dtstart_raw = get("DTSTART");
        let dtend_raw = get("DTEND");
        // V2-59: tham số TZID có trong DTSTART → giờ là giờ địa phương của
        // múi giờ đó (dùng tz cấu hình — parser không mang bảng Olson).
        let dtstart_params = get("DTSTART_PARAMS");
        let has_tzid = dtstart_params.contains("TZID=");
        let tz_opt = if has_tzid {
            Some(*crate::config::TZ_FALLBACK.get_or_init(|| chrono_tz::Asia::Ho_Chi_Minh))
        } else {
            None
        };
        let starts = match parse_ical_dt_tz(&dtstart_raw, tz_opt) {
            Some(t) => t,
            None => {
                errors.push(format!(
                    "sự kiện “{}”: DTSTART không đọc được ({}), bỏ qua",
                    title.chars().take(60).collect::<String>(),
                    dtstart_raw.chars().take(40).collect::<String>()
                ));
                continue;
            }
        };
        let ends = match parse_ical_dt_tz(&dtend_raw, tz_opt) {
            Some(t) if t >= starts => t,
            _ => {
                if dtstart_raw.len() == 8 {
                    // V2-82: sự kiện cả ngày kết thúc 23:59:59 cùng ngày
                    // (trước đây +23h = 23:00 rơi lệch ranh giới nửa đêm).
                    starts + Duration::hours(24) - Duration::seconds(1)
                } else {
                    starts + Duration::hours(1)
                }
            }
        };
        let all_day = dtstart_raw.len() == 8;
        let rrule_raw = get("RRULE").to_ascii_uppercase();
        let rrule = ["DAILY", "WEEKLY", "MONTHLY"]
            .into_iter()
            .find(|f| rrule_raw.contains(&format!("FREQ={f}")))
            .unwrap_or("NONE")
            .to_owned();
        let uid = get("UID");
        events.push(PendingEvent {
            title,
            body: ical_unescape(get("DESCRIPTION").trim()),
            location: ical_unescape(get("LOCATION").trim()),
            starts,
            ends,
            all_day,
            rrule,
            ical_uid: (!uid.trim().is_empty()).then(|| uid.trim().to_owned()),
        });
    }
    (events, errors)
}

/// Kết quả nhập iCal: số sự kiện tạo mới, bỏ qua trùng, lỗi từng dòng.
pub struct IcalImport {
    pub created: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Nhập iCal cho một người từ kết quả parse: bỏ qua sự kiện trùng ical_uid
/// đã có (nhập lại cùng file không nhân bản). Trả về báo cáo đủ để hiện UI.
pub async fn import_ical_parsed(
    pool: &PgPool,
    owner: Uuid,
    parsed: (Vec<PendingEvent>, Vec<String>),
    ip: Option<&str>,
) -> Result<IcalImport, String> {
    let (pending, mut errors) = parsed;
    let mut created = 0;
    let mut skipped = 0;
    for ev in pending {
        if let Some(uid) = ev.ical_uid.as_deref() {
            let exists = sqlx::query_scalar::<_, i64>(
                "select count(*) from calendar_events where owner_id = $1 and ical_uid = $2",
            )
            .bind(owner)
            .bind(uid)
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("lỗi tra UID: {e}"))?
            .unwrap_or(0);
            if exists > 0 {
                skipped += 1;
                continue;
            }
        }
        let title: String = ev.title.trim().chars().take(300).collect();
        // (phần chèn bên dưới đã được index unique owner+ical_uid chặn
        //  thêm ở tầng DB — xem 3.15 ở phần INSERT)
        if title.is_empty() {
            errors.push("sự kiện có SUMMARY chỉ toàn khoảng trắng, bỏ qua".into());
            continue;
        }
        if ev.ends < ev.starts {
            errors.push(format!("sự kiện “{title}”: kết thúc trước bắt đầu, bỏ qua"));
            continue;
        }
        let n = sqlx::query(
            "insert into calendar_events (owner_id, title, body, location, starts_at, ends_at, all_day, rrule, ical_uid)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             -- 3.15: index unique (owner_id, ical_uid) là rào cuối cùng cho
             -- hai request import đồng thời; thua cuộc coi như trùng (skip).
             on conflict (owner_id, ical_uid) where ical_uid is not null do nothing",
        )
        .bind(owner)
        .bind(&title)
        .bind(ev.body.chars().take(20_000).collect::<String>())
        .bind(ev.location.chars().take(300).collect::<String>())
        .bind(ev.starts)
        .bind(ev.ends)
        .bind(ev.all_day)
        .bind(&ev.rrule)
        .bind(ev.ical_uid)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi ghi sự kiện: {e}"))?
        .rows_affected();
        if n > 0 {
            created += 1;
        } else {
            skipped += 1;
        }
    }
    let _ = audit(
        pool,
        Some(owner),
        "calendar.imported",
        "",
        json!({ "created": created, "skipped": skipped, "errors": errors.len() }),
        ip,
    )
    .await;
    Ok(IcalImport {
        created,
        skipped,
        errors,
    })
}

/// Đọc một giá trị ngày/giờ iCal: `YYYYMMDD`, `YYYYMMDDTHHMMSSZ`,
/// hoặc có TZID (bỏ phần tham chiếu múi giờ, lấy giờ dạng nổi).
fn parse_ical_dt(raw: &str) -> Option<DateTime<Utc>> {
    parse_ical_dt_tz(raw, None)
}

/// Bản đầy đủ (V2-59): giá trị có TZIDPARAM → giờ địa phương theo `tz`
/// (truyền từ config); không TZID thì hành vi cũ (UTC nếu có Z, giờ nổi
/// vẫn hiểu là UTC như trước để không đổi semantics của import cũ).
fn parse_ical_dt_tz(raw: &str, tz: Option<chrono_tz::Tz>) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        let y = s[0..4].parse::<i32>().ok()?;
        let m = s[4..6].parse::<u32>().ok()?;
        let d = s[6..8].parse::<u32>().ok()?;
        return Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).single();
    }
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    // Trả về của khối if là Option<DateTime> (v2-59: nhánh có TZID hoặc UTC).
    if digits.len() >= 14 {
        let y = digits[0..4].parse::<i32>().ok()?;
        let mo = digits[4..6].parse::<u32>().ok()?;
        let d = digits[6..8].parse::<u32>().ok()?;
        let h = digits[8..10].parse::<u32>().ok()?;
        let mi = digits[10..12].parse::<u32>().ok()?;
        let se = digits[12..14].parse::<u32>().ok()?;
        let naive = chrono::NaiveDate::from_ymd_opt(y, mo, d)?.and_hms_opt(h, mi, se)?;
        if let Some(end_z) = s.strip_suffix('Z') {
            let _ = end_z; // đã có Z: giờ UTC thật
            return Some(naive.and_utc());
        }
        // V2-59: không Z + có TZID → giờ địa phương theo tz đưa vào.
        return match tz {
            Some(z) => naive
                .and_local_timezone(z)
                .single()
                .map(|dt| dt.with_timezone(&Utc)),
            None => Some(naive.and_utc()),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_normalized_and_deduped() {
        let tags = parse_tags(" #viec, chung ,viec,  ");
        assert_eq!(tags, vec!["viec".to_owned(), "chung".to_owned()]);
        assert!(normalize_tag("  ").is_none());
        assert!(normalize_tag("a b").is_none());
        let long: String = "x".repeat(33);
        assert!(normalize_tag(&long).is_none());
    }

    #[test]
    fn rrule_whitelist_accepts_known_cycles_only() {
        assert!(valid_rrule("DAILY"));
        assert!(valid_rrule("NONE"));
        assert!(!valid_rrule("HOURLY"));
        assert!(!valid_rrule("daily"));
    }

    #[test]
    fn monthly_advance_keeps_day_but_skips_short_months() {
        let t = Utc.with_ymd_and_hms(2026, 1, 31, 9, 0, 0).single().unwrap();
        // 1/31 + 1 tháng → 2 không có 31: bỏ.
        assert!(advance(t, "MONTHLY", 1).is_none());
        // 1/31 + 2 tháng → 3/31 giữ nguyên.
        let march = advance(t, "MONTHLY", 2).unwrap();
        assert_eq!(
            march,
            Utc.with_ymd_and_hms(2026, 3, 31, 9, 0, 0).single().unwrap()
        );
        let daily = advance(t, "DAILY", 3).unwrap();
        assert_eq!(
            daily,
            Utc.with_ymd_and_hms(2026, 2, 3, 9, 0, 0).single().unwrap()
        );
    }

    #[test]
    fn occurrences_cover_window_including_edges() {
        let e = EventRow {
            id: Uuid::new_v4(),
            owner_id: Uuid::new_v4(),
            title: "Đaily standup".into(),
            body: String::new(),
            location: String::new(),
            starts_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).single().unwrap(),
            ends_at: Utc
                .with_ymd_and_hms(2026, 12, 1, 9, 15, 0)
                .single()
                .unwrap(),
            all_day: false,
            rrule: "DAILY".into(),
            ical_uid: None,
            deleted_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let from = Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).single().unwrap();
        let to = Utc
            .with_ymd_and_hms(2026, 12, 4, 23, 59, 0)
            .single()
            .unwrap();
        let occ = expand_occurrences(&e, from, to);
        assert_eq!(occ.len(), 3, "3/12, 4/12 … phải có mặt: {occ:?}");
        assert_eq!(occ[0].0, e.starts_at + Duration::days(1));
    }

    #[test]
    fn ical_roundtrip_escape() {
        assert_eq!(ical_escape("a;b,c\nd\\"), "a\\;b\\,c\\nd\\\\");
        assert_eq!(ical_unescape("a\\;b\\,c\\nd\\\\"), "a;b,c\nd\\");
    }

    #[test]
    fn parse_ical_dt_formats() {
        let t = parse_ical_dt("20261211T090000Z").unwrap();
        assert_eq!(
            t,
            Utc.with_ymd_and_hms(2026, 12, 11, 9, 0, 0)
                .single()
                .unwrap()
        );
        let d = parse_ical_dt("20261211").unwrap();
        assert_eq!(
            d,
            Utc.with_ymd_and_hms(2026, 12, 11, 0, 0, 0)
                .single()
                .unwrap()
        );
        assert!(parse_ical_dt("rác").is_none());
        // TZID: bỏ tham chiếu, giờ vẫn đọc được.
        let tz = parse_ical_dt("TZID=Asia/Ho_Chi_Minh:20261211T090000").unwrap();
        assert_eq!(
            tz,
            Utc.with_ymd_and_hms(2026, 12, 11, 9, 0, 0)
                .single()
                .unwrap()
        );
    }
}
