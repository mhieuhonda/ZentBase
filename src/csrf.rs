//! G11 — chống CSRF cho mọi thao tác ghi của trình duyệt.
//!
//! Mô hình nhiều lớp, mỗi lớp độc lập với các lớp còn lại:
//!
//! 1. **Cookie `SameSite=Lax`** (G2): trình duyệt hiện đại không gắn cookie
//!    phiên vào POST từ site khác — lớp đầu tiên chặn ngay khi gửi.
//! 2. **Origin / Sec-Fetch-Site / Referer** (middleware dưới đây): mọi trình
//!    duyệt đều gửi ít nhất một trong các header này khi POST; giá trị
//!    `Sec-Fetch-Site` do chính trình duyệt gắn, trang tấn công không giả được.
//!    Nếu một trong các header có mặt mà chỉ ra site khác → 403.
//! 3. **Token trong biểu mẫu** (`zb_csrf`, bí mật riêng của từng phiên): mọi
//!    form của trang đã đăng nhập đều mang token; khi request có token thì
//!    token phải khớp. Lớp này che các trình duyệt cũ không gửi Origin.
//! 4. **`Authorization: Bearer` (API token)**: không phải quyền "xung quanh"
//!    (ambient) của trình duyệt — kẻ tấn công không thể khiến trình duyệt nạn
//!    nhân đính kèm header của API token → bỏ qua.
//! 5. **JSON `Content-Type`**: POST `application/json` qua site khác cần
//!    preflight CORS mà server không cấp — extractor `Json` đã ép đúng kiểu.
//!
//! Client không phải trình duyệt (curl, script) không gửi header nào của lớp 2
//! và không mang token: cho qua — CSRF chỉ có nghĩa với trình duyệt giữ cookie
//! phiên; script tự mang cookie là client được chủ động tin.
//!
//! Token đọc từ (a) trường form `zb_csrf` với body `application/x-www-form-urlencoded`,
//! (b) query `zb_csrf` cho form multipart (upload — không đọc body để giữ stream),
//! (c) header `X-CSRF-Token` cho client tùy biến.

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{ForbiddenTemplate, HtmlTemplate};

/// Tên trường / query / header mang token CSRF.
pub const FORM_FIELD: &str = "zb_csrf";
pub const HEADER: &str = "x-csrf-token";

/// Bí mật CSRF của một phiên còn sống — kèm user để ghi audit khi chặn.
#[derive(Clone)]
pub struct SessionGuard {
    pub user_id: Uuid,
    pub csrf_secret: String,
}

/// Tra bí mật CSRF theo token-hash của cookie phiên.
pub async fn load_session_guard(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<SessionGuard>, AppError> {
    let row = sqlx::query_as::<_, (Uuid, String)>(
        "select u.id, s.csrf_secret
         from sessions s join users u on u.id = s.user_id
         where s.token_hash = $1
           and s.revoked_at is null and s.expires_at > now() and u.is_active",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(user_id, csrf_secret)| SessionGuard {
        user_id,
        csrf_secret,
    }))
}

/// Middleware gắn vào mọi route: kiểm tra request ghi mang cookie phiên.
pub async fn csrf_guard(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let is_unsafe = matches!(
        req.method(),
        &axum::http::Method::POST
            | &axum::http::Method::PUT
            | &axum::http::Method::PATCH
            | &axum::http::Method::DELETE
    );
    let has_bearer = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("bearer"));
    let Some(cookie) = crate::auth::cookie_token(req.headers(), crate::auth::SESSION_COOKIE) else {
        // Không cookie phiên — không có gì để giả mạo, extractor phía trong lo.
        return next.run(req).await;
    };
    if !is_unsafe || has_bearer {
        return next.run(req).await;
    }
    let token_hash = crate::auth::token_hash(&cookie);
    let Some(guard) = state
        .meta
        .session_guard(&state.pool, &token_hash)
        .await
        .ok()
        .flatten()
    else {
        // Phiên không còn hợp lệ — để extractor trả 401 như thường.
        return next.run(req).await;
    };

    // Lớp 3: token nếu có — form, query (multipart) hoặc header.
    let (token, req) = supplied_token(req).await;
    if let Some(token) = token {
        if crate::auth::constant_time_eq(&token, &guard.csrf_secret) {
            return next.run(req).await;
        }
        tracing::warn!(user_id = %guard.user_id, "token CSRF sai");
        return forbidden(req.uri().path());
    }

    // Lớp 2: bằng chứng trình duyệt — phải chỉ ra cùng nguồn.
    if same_origin(req.headers()) {
        return next.run(req).await;
    }
    tracing::warn!(user_id = %guard.user_id, "chặn CSRF: request ghi từ site khác");
    forbidden(req.uri().path())
}

/// 403 thân thiện: JSON cho API, trang web cho còn lại.
fn forbidden(path: &str) -> Response {
    if path.starts_with("/api/") {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "error": "chống CSRF: token hoặc nguồn không hợp lệ" })),
        )
            .into_response();
    }
    (StatusCode::FORBIDDEN, HtmlTemplate(ForbiddenTemplate)).into_response()
}

/// Token từ query hoặc header — không đụng body (dùng cho multipart).
fn token_from_headers_or_query(req: &Request) -> Option<String> {
    if let Some(v) = req.headers().get(HEADER).and_then(|v| v.to_str().ok()) {
        return Some(v.to_owned());
    }
    let query = req.uri().query().unwrap_or_default();
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == FORM_FIELD {
            return percent_decode(v).filter(|s| !s.is_empty());
        }
    }
    None
}

/// Token của request (nếu có), đọc từ header / query / form urlencoded.
/// Multipart KHÔNG đọc body (giữ stream cho upload lớn) — form multipart
/// mang token qua query. Trả lại request nguyên vẹn để handler phía trong
/// đọc body như thường.
async fn supplied_token(req: Request) -> (Option<String>, Request) {
    // Header / query trước — rẻ, không đụng body.
    if let Some(from_head) = token_from_headers_or_query(&req) {
        return (Some(from_head), req);
    }
    let is_urlencoded = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let is_multipart = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    // 3.18: multipart cũng đọc token trong body (hidden input csrf_field) —
    // không còn token trong query string lộ vào access log/Referer. Chỉ quét
    // phần đầu body trong giới hạn nhỏ: token đứng trước các part tệp lớn.
    if is_multipart {
        let (parts, body) = req.into_parts();
        // Đọc tối đa 64 KB đầu — đủ chứa boundary + part csrf, không chờ tệp.
        let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
            Ok(b) => b,
            Err(_) => return (None, Request::from_parts(parts, Body::empty())),
        };
        let token = multipart_token(&bytes).or_else(|| {
            // Quá 64 KB không thấy part csrf (csrf đặt sau tệp lớn) — không
            // token: rơi vào lớp 2 same-origin phía trên.
            None
        });
        let req = Request::from_parts(parts, Body::from(bytes));
        return (token, req);
    }
    if !is_urlencoded {
        return (None, req);
    }
    // Body form chỉ vài KB; buffer để đọc rồi gắn lại cho extractor phía trong.
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, 4 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return (None, Request::from_parts(parts, Body::empty())),
    };
    let mut token = None;
    for pair in bytes.split(|b| *b == b'&') {
        let Some(eq) = pair.iter().position(|b| *b == b'=') else {
            continue;
        };
        let (k, v) = (&pair[..eq], &pair[eq + 1..]);
        if k == FORM_FIELD.as_bytes() {
            let decoded = percent_decode_bytes(v);
            if !decoded.is_empty() {
                token = String::from_utf8(decoded).ok();
            }
            break;
        }
    }
    let req = Request::from_parts(parts, Body::from(bytes));
    (token, req)
}

/// Sec-Fetch-Site / Origin / Referer phải chỉ ra cùng nguồn (nếu có mặt).
/// Trả về false khi có bằng chứng trái nguồn; true khi không có header nào.
fn same_origin(headers: &HeaderMap) -> bool {
    // Sec-Fetch-Site là quyết định cuối cùng khi có: trình duyệt tự gắn.
    // "none" là request ngoài bối cảnh trang (gõ URL, extension, công cụ) —
    // không phải bằng chứng cùng nguồn nên không được coi là đã qua lớp 2.
    if let Some(site) = header_str(headers, "sec-fetch-site") {
        return matches!(site.as_str(), "same-origin" | "same-site");
    }
    let Some(host) = header_str(headers, "host") else {
        return true; // không có Host thì không so được — để lớp khác lo
    };
    if let Some(origin) = header_str(headers, "origin") {
        return url_host(&origin).as_deref() == Some(host.as_str());
    }
    if let Some(referer) = header_str(headers, "referer") {
        return url_host(&referer).as_deref() == Some(host.as_str());
    }
    true
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_owned())
}

/// Lấy host (kèm cổng) từ một URL / Origin tuyệt đối. Origin "null" (iframe
/// sandbox, data: URL) coi như không có host — luôn sai nguồn.
fn url_host(raw: &str) -> Option<String> {
    if raw == "null" {
        return None;
    }
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or(raw);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = authority.split('@').next_back().unwrap_or_default();
    if host.is_empty() {
        None
    } else {
        Some(host.to_owned())
    }
}

/// Giải mã percent đơn giản cho giá trị query / form.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = percent_decode_bytes(raw.as_bytes());
    String::from_utf8(bytes).ok()
}

fn percent_decode_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < raw.len() => {
                let hex = &raw[i + 1..i + 3];
                if let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(hex), 16) {
                    out.push(byte);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn hm(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_static(k),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn same_origin_judges_browser_evidence() {
        let none = hm(&[]);
        assert!(same_origin(&none), "không header → không phải trình duyệt");
        assert!(same_origin(&hm(&[("sec-fetch-site", "same-origin")])));
        assert!(same_origin(&hm(&[("sec-fetch-site", "same-site")])));
        assert!(!same_origin(&hm(&[("sec-fetch-site", "cross-site")])));
        // "none" = request ngoài trang (gõ URL / extension) — không phải
        // bằng chứng cùng nguồn, phải rơi xuống lớp token.
        assert!(!same_origin(&hm(&[("sec-fetch-site", "none")])));
        assert!(same_origin(&hm(&[
            ("host", "zentbase.local"),
            ("origin", "https://zentbase.local")
        ])));
        assert!(!same_origin(&hm(&[
            ("host", "zentbase.local"),
            ("origin", "https://evil.example")
        ])));
        assert!(!same_origin(&hm(&[
            ("host", "zentbase.local"),
            ("origin", "null")
        ])));
        assert!(same_origin(&hm(&[
            ("host", "app.example.com:8080"),
            ("referer", "https://app.example.com:8080/app/notes")
        ])));
        assert!(!same_origin(&hm(&[
            ("host", "app.example.com:8080"),
            ("referer", "http://evil.example/fake")
        ])));
        // Sec-Fetch-Site ưu tiên: có Origin xấu nhưng fetch-site cùng nguồn.
        assert!(same_origin(&hm(&[
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://evil.example")
        ])));
    }

    #[test]
    fn url_host_extracts_authority() {
        assert_eq!(
            url_host("https://app.example.com:8080/path?x"),
            Some("app.example.com:8080".into())
        );
        assert_eq!(url_host("http://localhost"), Some("localhost".into()));
        assert_eq!(url_host("null"), None);
    }

    #[test]
    fn percent_decode_handles_form_encoding() {
        assert_eq!(percent_decode("a%20b+c"), Some("a b c".into()));
        assert_eq!(percent_decode("deadbeef"), Some("deadbeef".into()));
        assert_eq!(percent_decode("%zz"), Some("%zz".into()));
    }
}

/// Tìm part `zb_csrf` trong 64 KB đầu của body multipart (3.18): part thường
/// đứng trước các part tệp (csrf_field.html render đầu form).
fn multipart_token(buf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    for raw in text.split("--") {
        // part dạng: headers\r\n\r\nvalue — chỉ lấy part có name="zb_csrf".
        let lower = raw.to_ascii_lowercase();
        if let Some(pos) = lower.find("name=\"zb_csrf\"") {
            let after = &raw[pos + "name=\"zb_csrf\"".len()..];
            if let Some(body_start) = after.find("\r\n\r\n") {
                let val = &after[body_start + 4..];
                let val = val.trim_end_matches('\r').trim();
                if !val.is_empty() && !val.starts_with("--") {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}
