//! Xác thực: mật khẩu Argon2id, token phiên, cookie, tra cứu phiên và người dùng hiện tại.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::http::header::COOKIE;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::error::AppError;

pub const SESSION_COOKIE: &str = "zb_session";

// ---------- mật khẩu ----------

/// Băm mật khẩu bằng Argon2id với tham số mặc định (19 MiB, t=2, p=1).
pub fn hash_password(password: &str) -> Result<String, AppError> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| AppError(anyhow::anyhow!("lỗi băm mật khẩu: {e}")))?;
    Ok(hash.to_string())
}

/// So khớp mật khẩu với bản băm đã lưu.
pub fn verify_password(password: &str, stored: &str) -> bool {
    PasswordHash::new(stored)
        .and_then(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed))
        .is_ok()
}

/// Xác minh bằng bản băm "mồi" khi tài khoản không tồn tại, để thời gian phản hồi
/// không khác nhau giữa "sai tài khoản" và "sai mật khẩu" (chống dò tài khoản).
pub fn dummy_verify(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let hash = DUMMY.get_or_init(|| {
        hash_password("zentbase-mồi-cho-thời-gian-phản-hồi-đều").unwrap_or_default()
    });
    let _ = verify_password(password, hash);
}

// ---------- token phiên ----------

/// Sinh token phiên ngẫu nhiên 32 byte, trả về dạng hex; DB chỉ lưu SHA-256 của nó.
pub fn new_session_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

/// Sinh chuỗi hex từ bytes; dùng chung cho token phiên và tên bảng vật lý.
pub fn hex32(bytes: &[u8]) -> String {
    hex_encode(bytes)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn token_hash(token: &str) -> String {
    hex_encode(&Sha256::digest(token.as_bytes()))
}

/// So sánh hai chuỗi bí mật trong thời gian hằng số (chống timing attack).
/// Trả false khi độ dài khác nhau sau khi vẫn quét hết — không rò sớm.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        // Vẫn duyệt để thời gian không phụ thuộc vị trí khác biệt đầu tiên.
        let n = a.len().max(b.len());
        let mut diff: u8 = 1;
        for i in 0..n {
            let x = a.get(i).copied().unwrap_or(0);
            let y = b.get(i).copied().unwrap_or(0);
            diff |= x ^ y;
        }
        diff == 0 && a.len() == b.len()
    } else {
        let mut diff: u8 = 0;
        for i in 0..a.len() {
            diff |= a[i] ^ b[i];
        }
        diff == 0
    }
}

// ---------- cookie ----------

pub fn session_cookie(token: &str, config: &Config) -> String {
    let secure = if config.secure_cookies {
        "; Secure"
    } else {
        ""
    };
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        config.session_ttl_secs
    )
}

pub fn clear_session_cookie(config: &Config) -> String {
    let secure = if config.secure_cookies {
        "; Secure"
    } else {
        ""
    };
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}")
}

/// Lấy giá trị một cookie từ header; parser tối giản, đủ dùng cho cookie hệ thống.
pub fn cookie_token(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    // PH4-3: giữ cookie theo tên CUỐI (cookie jar chuẩn: tên trùng thì
    // bản mới ghi đè) — trước đây find_map lấy bản đầu theo thứ tự header.
    raw.split(';')
        .filter_map(|pair| {
            let mut parts = pair.trim().splitn(2, '=');
            let key = parts.next()?;
            if key == name {
                parts.next().map(str::to_owned)
            } else {
                None
            }
        })
        .last()
}

// ---------- hàng đợi DB ----------

#[derive(sqlx::FromRow)]
pub struct LoginUserRow {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
}

#[derive(sqlx::FromRow, Clone)]
pub struct SessionUserRow {
    pub id: Uuid,
    pub username: String,
    pub email: String,
    pub display_name: String,
    /// Cờ bootstrap (G1); từ G2 vai thật đọc từ user_roles, giữ để đối chiếu và báo cáo.
    #[allow(dead_code)]
    pub is_bootstrap_admin: bool,
    pub session_id: Uuid,
    pub expires_at: DateTime<Utc>,
    /// Bí mật CSRF của phiên (G11); rỗng khi xác thực bằng API token.
    pub csrf_secret: String,
    /// Hoạt động cuối của phiên (G11) — hết hạn không hoạt động dựa vào cột này.
    pub last_seen_at: DateTime<Utc>,
    /// Vai toàn cục có thứ bậc cao nhất của người dùng (owner > admin > member > viewer).
    pub role_key: Option<String>,
    pub role_name: Option<String>,
    /// Ngôn ngữ giao diện ưu tiên của người dùng (G12); null / lạ về VI.
    pub locale: Option<String>,
}

/// Tra cứu phiên còn hiệu lực từ token cookie; đồng thời gia hạn trượt khi gần
/// hết hạn và chấm hoạt động cuối (throttle 1 phút, G11). Phiên lặng hơn
/// `ZB_SESSION_IDLE_MINUTES` coi như hết hạn không hoạt động.
pub async fn session_user(
    pool: &PgPool,
    headers: &HeaderMap,
    config: &Config,
) -> anyhow::Result<Option<SessionUserRow>> {
    let Some(token) = cookie_token(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    let row = sqlx::query_as::<_, SessionUserRow>(
        "select u.id, u.username, u.email, u.display_name, u.is_bootstrap_admin,
                s.id as session_id, s.expires_at, s.csrf_secret, s.last_seen_at,
                u.locale,
                r.key as role_key, r.name as role_name
         from sessions s
         join users u on u.id = s.user_id
         left join lateral (
             select ro.key, ro.name
             from user_roles ur
             join roles ro on ro.id = ur.role_id
             where ur.user_id = u.id and ur.base_id is null
             order by case ro.key
                 when 'owner' then 0 when 'admin' then 1 when 'member' then 2 else 3 end
             limit 1
         ) r on true
         where s.token_hash = $1
           and s.revoked_at is null
           and s.expires_at > now()
           and s.last_seen_at > now() - make_interval(secs => $2)
           and u.is_active",
    )
    .bind(token_hash(&token))
    .bind(config.session_idle_secs as i32)
    .fetch_optional(pool)
    .await?;

    if let Some(row) = &row {
        let ttl = chrono::Duration::seconds(config.session_ttl_secs as i64);
        let near_expiry = row.expires_at - Utc::now() < ttl / 2;
        let seen_stale = Utc::now() - row.last_seen_at > chrono::Duration::seconds(60);
        if near_expiry || seen_stale {
            // V2-53: absolute timeout — sliding renewal không kéo dài quá
            // trần absolute (mặc định 30 ngày) để tab nền không giữ phiên vô hạn.
            sqlx::query(
                "update sessions
                 set expires_at = least(now() + make_interval(secs => $1), absolute_expires_at),
                     last_seen_at = now()
                 where id = $2",
            )
            .bind(config.session_ttl_secs as i32)
            .bind(row.session_id)
            .execute(pool)
            .await?;
        }
    }
    Ok(row)
}

// ---------- token API (G8) ----------

/// Người dùng xác thực qua API token, kèm scope đọc / ghi của token đó.
#[derive(Clone)]
pub struct ResolvedAuth {
    pub user: SessionUserRow,
    pub scopes: Vec<String>,
}

/// Giá trị sau "Bearer " của header Authorization, nếu có.
pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    use axum::http::header::AUTHORIZATION;
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (kind, value) = raw.split_once(' ')?;
    if kind.eq_ignore_ascii_case("bearer") && !value.trim().is_empty() {
        Some(value.trim().to_owned())
    } else {
        None
    }
}

/// Tra cứu API token còn hiệu lực. None = token sai / đã thu hồi / đã hết hạn.
/// Cập nhật last_used_at theo nhịp 1 phút để không ghi DB mỗi request.
pub async fn resolve_api_token(pool: &PgPool, token: &str) -> anyhow::Result<Option<ResolvedAuth>> {
    if !token.starts_with("zt_") {
        return Ok(None);
    }
    #[derive(sqlx::FromRow)]
    struct TokenRow {
        user_id: Uuid,
        scopes: serde_json::Value,
        last_used_at: Option<DateTime<Utc>>,
    }
    let Some(row) = sqlx::query_as::<_, TokenRow>(
        "select user_id, scopes, last_used_at
         from api_tokens
         where token_hash = $1
           and revoked_at is null
           and (expires_at is null or expires_at > now())",
    )
    .bind(token_hash(token))
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    // Người dùng + vai theo đúng truy vấn của phiên đăng nhập: token đi qua
    // cùng tầng phân quyền, chỉ khác nguồn xác thực (không có bản ghi session).
    let user = sqlx::query_as::<_, SessionUserRow>(
        "select u.id, u.username, u.email, u.display_name, u.is_bootstrap_admin,
                '00000000-0000-0000-0000-000000000000'::uuid as session_id,
                now() + interval '1 day' as expires_at,
                '' as csrf_secret, now() as last_seen_at,
                u.locale,
                r.key as role_key, r.name as role_name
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
         where u.id = $1 and u.is_active",
    )
    .bind(row.user_id)
    .fetch_optional(pool)
    .await?;
    let Some(user) = user else {
        return Ok(None);
    };
    let scopes = row
        .scopes
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let stale = row
        .last_used_at
        .is_none_or(|t| Utc::now() - t > chrono::Duration::seconds(60));
    if stale {
        sqlx::query("update api_tokens set last_used_at = now() where token_hash = $1")
            .bind(token_hash(token))
            .execute(pool)
            .await?;
    }
    Ok(Some(ResolvedAuth { user, scopes }))
}

pub async fn create_session(
    pool: &PgPool,
    user_id: Uuid,
    user_agent: &str,
    ip: Option<&str>,
    ttl_secs: u64,
) -> Result<String, AppError> {
    let token = new_session_token();
    // Bí mật CSRF riêng cho phiên (G11) — mọi biểu mẫu của phiên mang theo nó.
    let csrf_secret = new_session_token();
    sqlx::query(
        "insert into sessions (user_id, token_hash, user_agent, ip, expires_at, csrf_secret)
         values ($1, $2, $3, $4::inet, now() + make_interval(secs => $5), $6)",
    )
    .bind(user_id)
    .bind(token_hash(&token))
    .bind(user_agent)
    .bind(ip)
    .bind(ttl_secs as i32)
    .bind(csrf_secret)
    .execute(pool)
    .await?;
    Ok(token)
}

pub async fn revoke_session(pool: &PgPool, session_id: Uuid) -> Result<(), AppError> {
    sqlx::query("update sessions set revoked_at = now() where id = $1")
        .bind(session_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Thu hồi một phiên, chỉ khi phiên thuộc đúng người yêu cầu (G11: danh sách
/// thiết bị). Trả về false nếu phiên không phải của họ — không lộ gì thêm.
pub async fn revoke_session_of(
    pool: &PgPool,
    session_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let affected = sqlx::query(
        "update sessions set revoked_at = now()
         where id = $1 and user_id = $2 and revoked_at is null",
    )
    .bind(session_id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Thu hồi toàn bộ phiên của người dùng; trả về số phiên bị thu hồi.
pub async fn revoke_all_sessions(
    pool: &PgPool,
    user_id: Uuid,
    except: Option<Uuid>,
) -> Result<u64, AppError> {
    let result = sqlx::query(
        "update sessions set revoked_at = now()
         where user_id = $1 and revoked_at is null and ($2::uuid is null or id <> $2)",
    )
    .bind(user_id)
    .bind(except)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Ghi một dòng audit log; audit là một phần của thao tác ghi nên lỗi được trả về cho caller.
pub async fn audit(
    pool: &PgPool,
    actor: Option<Uuid>,
    action: &str,
    target: &str,
    detail: serde_json::Value,
    ip: Option<&str>,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into audit_log (actor_id, action, target, detail, ip) values ($1, $2, $3, $4, $5::inet)",
    )
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(detail)
    .bind(ip)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- kiểm tra dữ liệu đăng ký ----------

pub fn valid_username(s: &str) -> Result<(), &'static str> {
    let len = s.chars().count();
    if !(3..=32).contains(&len) {
        return Err("Tên người dùng cần từ 3 đến 32 ký tự.");
    }
    if !s.chars().next().unwrap().is_ascii_alphanumeric() {
        return Err("Tên người dùng phải bắt đầu bằng chữ hoặc số.");
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err("Tên người dùng chỉ gồm chữ, số, dấu chấm, gạch dưới và gạch ngang.");
    }
    // G19: tiền tố plugin- dành cho tài khoản service của plugin backend.
    if s.starts_with("plugin-") {
        return Err("Tiền tố \"plugin-\" dành cho tài khoản kỹ thuật của hệ plugin.");
    }
    Ok(())
}

/// Kiểm tra dạng email cơ bản; xác thực thư wirklich chỉ có ý nghĩa khi có gửi thư thật (mục G11+).
pub fn valid_email(s: &str) -> Result<(), &'static str> {
    let Some((local, domain)) = s.rsplit_once('@') else {
        return Err("Email không đúng định dạng.");
    };
    let ok = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !s.contains(' ');
    if ok {
        Ok(())
    } else {
        Err("Email không đúng định dạng.")
    }
}

pub fn valid_password(p: &str) -> Result<(), &'static str> {
    if p.len() < 10 {
        return Err("Mật khẩu cần ít nhất 10 ký tự.");
    }
    if p.len() > 128 {
        return Err("Mật khẩu quá dài (tối đa 128 ký tự).");
    }
    if COMMON_PASSWORDS.contains(&p.to_lowercase().as_str()) {
        return Err("Mật khẩu quá phổ biến, hãy chọn mật khẩu khó đoán hơn.");
    }
    Ok(())
}

const COMMON_PASSWORDS: &[&str] = &[
    "123456",
    "1234567",
    "12345678",
    "123456789",
    "1234567890",
    "111111",
    "000000",
    "121212",
    "123123",
    "654321",
    "abc123",
    "qwerty",
    "qwerty123",
    "qwertyuiop",
    "password",
    "password1",
    "password123",
    "passw0rd",
    "iloveyou",
    "admin",
    "admin123",
    "administrator",
    "letmein",
    "welcome",
    "monkey",
    "dragon",
    "sunshine",
    "princess",
    "football",
    "baseball",
    "zaq12wsx",
    "1q2w3e4r",
    "1qaz2wsx",
    "conghoa",
    "hanoi",
    "matkhau",
    "matkhau123",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_roundtrip() {
        let hash = hash_password("một-mật-khẩu-đáng-tin-cậy-2026").expect("băm phải thành công");
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("một-mật-khẩu-đáng-tin-cậy-2026", &hash));
        assert!(!verify_password("sai-mật-khẩu", &hash));
    }

    #[test]
    fn token_hash_is_deterministic_and_hex() {
        let token = new_session_token();
        assert_eq!(token.len(), 64);
        let h1 = token_hash(&token);
        let h2 = token_hash(&token);
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
    }

    #[test]
    fn cookie_token_parses_known_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            COOKIE,
            "other=1; zb_session=abc123; more=x"
                .parse()
                .expect("header hợp lệ"),
        );
        assert_eq!(
            cookie_token(&headers, "zb_session").as_deref(),
            Some("abc123")
        );
        assert_eq!(cookie_token(&headers, "missing"), None);
    }

    #[test]
    fn username_rules() {
        assert!(valid_username("mhieuhonda").is_ok());
        assert!(valid_username("ab").is_err());
        assert!(valid_username(".batdau").is_err());
        assert!(valid_username("co khoang trang").is_err());
        assert!(valid_username("honda.99-x").is_ok());
        // G19: tiền tố plugin- là của tài khoản service.
        assert!(valid_username("plugin-do-vs").is_err());
    }

    #[test]
    fn email_and_password_rules() {
        assert!(valid_email("hieu@zentbase.dev").is_ok());
        assert!(valid_email("khong-email").is_err());
        assert!(valid_email("@zentbase.dev").is_err());
        assert!(valid_password("du-doan-roi-2026").is_ok());
        assert!(valid_password("ngan1").is_err());
        assert!(valid_password("password123").is_err());
    }
}
