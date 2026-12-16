//! Bình luận trên bản ghi và tệp (G6), kèm @mention và đếm chưa đọc.
//!
//! Một bình luận thuộc đúng một đích: bản ghi (table_id + record_id) hoặc
//! tệp (file_id). @username trong nội dung được so khớp với người dùng đang
//! hoạt động; người được nhắc nhận thông báo riêng từng dòng.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;

/// Giới hạn nội dung: đủ cho một nhận xét việc, đủ ngắn để panel gọn.
pub const BODY_MAX_CHARS: usize = 2000;
/// Số bình luận lấy về mỗi lần xem.
pub const LIST_LIMIT: i64 = 100;

/// Đích của một bình luận.
#[derive(Clone, Copy)]
pub enum Target {
    Record { table_id: Uuid, record_id: Uuid },
    File { file_id: Uuid },
}

/// Tách các thẻ @mention trong nội dung: chữ / số / . _ - nối ngay sau dấu @.
/// @ đứng sau ký tự chữ (email kiểu a@ten) không tính là mention.
/// Trả về danh sách username đã thấy; đối chiếu với DB do nơi gọi.
pub fn mention_candidates(body: &str) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    let mut current: Option<String> = None;
    let mut prev_word = false; // ký tự liền trước là chữ / số (dấu @ khi đó thuộc email)
    for ch in body.chars() {
        if ch == '@' {
            if let Some(token) = current.take() {
                found.push(token);
            }
            current = if prev_word { None } else { Some(String::new()) };
        } else if let Some(token) = current.as_mut() {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
                token.push(ch);
            } else {
                let token = current.take().unwrap_or_default();
                if !token.is_empty() {
                    found.push(token);
                }
            }
        }
        prev_word = ch.is_ascii_alphanumeric() || ch == '@';
    }
    if let Some(token) = current.take() {
        if !token.is_empty() {
            found.push(token);
        }
    }
    found.retain(|s| (3..=32).contains(&s.chars().count()));
    found.dedup();
    found
}

// ---------- dòng DB ----------

#[derive(sqlx::FromRow)]
pub struct CommentRow {
    pub id: Uuid,
    pub body: String,
    pub mentions: Vec<Uuid>,
    pub author: String,
    pub author_id: Uuid,
    pub created_at: DateTime<Utc>,
}

pub async fn list_comments(pool: &PgPool, target: Target) -> Result<Vec<CommentRow>, AppError> {
    let rows = sqlx::query_as::<_, CommentRow>(
        "select c.id, c.body, c.mentions, c.author_id, u.username as author, c.created_at
         from comments c
         join users u on u.id = c.author_id
         where ($1::uuid is null or (c.table_id = $1 and c.record_id = $2))
           and ($3::uuid is null or c.file_id = $3)
         order by c.created_at desc limit $4",
    )
    .bind(match target {
        Target::Record { table_id, .. } => Some(table_id),
        Target::File { .. } => None,
    })
    .bind(match target {
        Target::Record { record_id, .. } => Some(record_id),
        Target::File { .. } => None,
    })
    .bind(match target {
        Target::Record { .. } => None,
        Target::File { file_id } => Some(file_id),
    })
    .bind(LIST_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Đếm bình luận chưa đọc: của người khác, mới hơn mốc đọc của người xem.
pub async fn unread_count(pool: &PgPool, user: Uuid, target: Target) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from comments c
         left join comment_reads r
           on r.user_id = $1
          and r.table_id is not distinct from c.table_id
          and r.record_id is not distinct from c.record_id
          and r.file_id is not distinct from c.file_id
         where ($2::uuid is null or (c.table_id = $2 and c.record_id = $3))
           and ($4::uuid is null or c.file_id = $4)
           and c.author_id <> $1
           and c.created_at > coalesce(r.read_at, to_timestamp(0))",
    )
    .bind(user)
    .bind(match target {
        Target::Record { table_id, .. } => Some(table_id),
        Target::File { .. } => None,
    })
    .bind(match target {
        Target::Record { record_id, .. } => Some(record_id),
        Target::File { .. } => None,
    })
    .bind(match target {
        Target::Record { .. } => None,
        Target::File { file_id } => Some(file_id),
    })
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// Đánh dấu người dùng đã đọc mọi bình luận hiện có của đích.
/// Conflict target khớp index biểu thức (coalesce gốc-NULL theo quy ước uuid 0).
pub async fn mark_read(pool: &PgPool, user: Uuid, target: Target) -> Result<(), AppError> {
    let (table_id, record_id, file_id) = match target {
        Target::Record {
            table_id,
            record_id,
        } => (Some(table_id), Some(record_id), None),
        Target::File { file_id } => (None, None, Some(file_id)),
    };
    sqlx::query(
        "insert into comment_reads (user_id, table_id, record_id, file_id, read_at)
         values ($1, $2, $3, $4, now())
         on conflict (user_id,
                      coalesce(table_id,   '00000000-0000-0000-0000-000000000000'::uuid),
                      coalesce(record_id, '00000000-0000-0000-0000-000000000000'::uuid),
                      coalesce(file_id,   '00000000-0000-0000-0000-000000000000'::uuid))
         do update set read_at = now()",
    )
    .bind(user)
    .bind(table_id)
    .bind(record_id)
    .bind(file_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- tạo / xoá ----------

/// Thêm bình luận: validate độ dài, so khớp mention với người dùng thật,
/// ghi thông báo cho từng người được nhắc (trừ chính tác giả).
pub async fn create_comment(
    pool: &PgPool,
    author: Uuid,
    target: Target,
    body: &str,
) -> Result<CommentRow, AppError> {
    let body = body.trim();
    if body.is_empty() {
        return Err(AppError(anyhow::anyhow!("bình luận không được để trống")));
    }
    if body.chars().count() > BODY_MAX_CHARS {
        return Err(AppError(anyhow::anyhow!(
            "bình luận tối đa {BODY_MAX_CHARS} ký tự"
        )));
    }

    // So khớp mention với username (không phân biệt hoa thường).
    let candidates = mention_candidates(body);
    let lower: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();
    let matched: Vec<(Uuid, String)> = if lower.is_empty() {
        vec![]
    } else {
        sqlx::query_as(
            "select id, username from users
             where is_active and not is_service and lower(username) = any($1)
             order by username",
        )
        .bind(&lower)
        .fetch_all(pool)
        .await?
    };
    let mention_ids: Vec<Uuid> = matched.iter().map(|(id, _)| *id).collect();

    let (table_id, record_id, file_id) = match target {
        Target::Record {
            table_id,
            record_id,
        } => (Some(table_id), Some(record_id), None),
        Target::File { file_id } => (None, None, Some(file_id)),
    };
    let id: Uuid = sqlx::query_scalar(
        "insert into comments (table_id, record_id, file_id, author_id, body, mentions)
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(table_id)
    .bind(record_id)
    .bind(file_id)
    .bind(author)
    .bind(body)
    .bind(&mention_ids)
    .fetch_one(pool)
    .await?;

    // Thông báo cho người được nhắc (bỏ chính tác giả).
    let link = comment_link(pool, target).await?;
    let author_name: String = sqlx::query_scalar("select username from users where id = $1")
        .bind(author)
        .fetch_one(pool)
        .await?;
    let preview = body.chars().take(160).collect::<String>();
    for (uid, _) in &matched {
        if *uid == author {
            continue;
        }
        sqlx::query(
            "insert into notifications (user_id, kind, body, link)
             values ($1, 'comment_mention', $2, $3)",
        )
        .bind(uid)
        .bind(format!("@{author_name} nhắc bạn trong: {preview}"))
        .bind(&link)
        .execute(pool)
        .await?;
    }

    let row = sqlx::query_as::<_, CommentRow>(
        "select c.id, c.body, c.mentions, c.author_id, u.username as author, c.created_at
         from comments c join users u on u.id = c.author_id where c.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// Đường dẫn đến chỗ bình luận: panel của view đầu tiên với bản ghi,
/// trang preview với tệp.
async fn comment_link(pool: &PgPool, target: Target) -> Result<String, AppError> {
    let link = match target {
        Target::File { file_id } => format!("/app/files/{file_id}"),
        Target::Record {
            table_id,
            record_id,
        } => {
            let view: Option<Uuid> = sqlx::query_scalar(
                "select id from db_views where table_id = $1 order by position, created_at limit 1",
            )
            .bind(table_id)
            .fetch_optional(pool)
            .await?;
            match view {
                Some(v) => format!("/app/views/{v}/records/{record_id}/panel"),
                None => format!("/app/tables/{table_id}"),
            }
        }
    };
    Ok(link)
}

/// Xoá bình luận: tác giả hoặc admin (FILE_MANAGE). Trả về false nếu không tìm thấy.
pub async fn delete_comment(
    pool: &PgPool,
    user: Uuid,
    is_admin: bool,
    comment_id: Uuid,
) -> Result<bool, AppError> {
    let rows = sqlx::query("delete from comments where id = $1 and ($2 or author_id = $3)")
        .bind(comment_id)
        .bind(is_admin)
        .bind(user)
        .execute(pool)
        .await?
        .rows_affected();
    Ok(rows > 0)
}

// ---------- thông báo ----------

#[derive(sqlx::FromRow)]
pub struct NotificationRow {
    pub id: i64,
    pub kind: String,
    pub body: String,
    pub link: String,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub async fn list_notifications(
    pool: &PgPool,
    user: Uuid,
    limit: i64,
) -> Result<Vec<NotificationRow>, AppError> {
    let rows = sqlx::query_as::<_, NotificationRow>(
        "select id, kind, body, link, read_at, created_at
         from notifications where user_id = $1
         order by id desc limit $2",
    )
    .bind(user)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn unread_notifications(pool: &PgPool, user: Uuid) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from notifications where user_id = $1 and read_at is null",
    )
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// Đánh dấu mọi thông báo của người dùng là đã đọc.
pub async fn mark_all_read(pool: &PgPool, user: Uuid) -> Result<u64, AppError> {
    let rows = sqlx::query(
        "update notifications set read_at = now()
         where user_id = $1 and read_at is null",
    )
    .bind(user)
    .execute(pool)
    .await?;
    Ok(rows.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_parsing_handles_common_text() {
        let got = mention_candidates("chờ @an.nguyen duyệt giúp @bui_thi_mai nhé");
        assert_eq!(got, vec!["an.nguyen", "bui_thi_mai"]);

        // @ trong email không tính là mention (ký tự liền trước là chữ).
        let got = mention_candidates("@dau-quet email a@zentbase.dev @oi");
        // "oi" chỉ 2 ký tự — dưới mức username ngắn nhất, bị loại.
        assert_eq!(got, vec!["dau-quet"]);

        let got = mention_candidates("không có mention nào cả");
        assert!(got.is_empty());

        // @ cuối chuỗi vẫn đóng token đúng cách.
        assert_eq!(mention_candidates("@loan32"), vec!["loan32"]);
    }

    #[test]
    fn mention_length_is_limited_to_username_rules() {
        // Dài hơn 32 ký tự bị loại (username tối đa 32).
        let long = format!("@{}", "a".repeat(40));
        assert!(mention_candidates(&long).is_empty());
        // Ngắn hơn 3 ký tự bị loại.
        assert!(mention_candidates("@ab").is_empty());
    }
}
