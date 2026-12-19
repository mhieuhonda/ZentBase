//! G10 — cache trong process cho metadata nóng và ETag cho tài nguyên tĩnh.
//!
//! Ba tầng cache không đồng bộ (không Redis, không TTL background sweep):
//!
//! * **Quyền toàn cục** — truy vấn `load_permissions` chạy trên mọi request
//!   qua extractor `CurrentUser`; TTL ngắn để đổi vai phát tác trong vài giây,
//!   kèm huỷ ghi ngay khi admin đổi vai.
//! * **Schema bảng** — `load_schema` đọc 2 bảng metadata mỗi thao tác grid
//!   (cuộn, sửa ô, mở panel); TTL ngắn và huỷ ghi khi thêm / xoá trường,
//!   đổi tên hay xoá bảng.
//! * **ETag / 304** — tệp tĩnh và blob tệp (preview, thumbnail, tải xuống)
//!   trả ETag mạnh từ checksum; client gửi `If-None-Match` nhận 304 không
//!   tốn băng thông.
//!
//! Đây là cache của một process đơn; mọi thực thể chạy chung một binary nên
//! huỷ ghi ở một node là đủ cho chính node đó. Nếu sau này tách nhiều node
//! thì hạ TTL xuống hoặc bỏ cache này — đúng nguyên tắc "đo được chứ không
//! cảm tính" của G10.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::data::{self, TableSchema};
use crate::error::AppError;

/// Giới hạn dưới của TTL để cache không bao giờ lưu quá lâu gây lệch dữ liệu.
pub const META_TTL: Duration = Duration::from_secs(5);

/// Bảng hash nhỏ có TTL; hết hạn thì mục tự coi như miss ở lần đọc sau.
pub struct TtlCache<K, T> {
    ttl: Duration,
    inner: Mutex<HashMap<K, (Instant, Arc<T>)>>,
}

impl<K: Eq + std::hash::Hash + Clone, T> TtlCache<K, T> {
    pub fn new(ttl: Duration) -> Self {
        TtlCache {
            ttl,
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Giá trị còn hạn của `key`, hoặc `None` nếu chưa có / đã hết hạn.
    pub fn get(&self, key: &K) -> Option<Arc<T>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(key) {
            Some((at, value)) if at.elapsed() < self.ttl => Some(Arc::clone(value)),
            _ => {
                // Lục xốp tại chỗ: mục hết hạn bị vứt ngay khi bị đọc.
                guard.remove(key);
                None
            }
        }
    }

    /// Ghi đè giá trị của `key`, trả về arc chia sẻ cho người vừa ghi.
    pub fn insert(&self, key: K, value: T) -> Arc<T> {
        let arc = Arc::new(value);
        self.inner
            .lock()
            // Mutex chỉ bị poison khi một luồng khác panic giữa chừng; dữ liệu
            // cache vẫn dùng được nên lấy lại guard thay vì lan panic.
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), Arc::clone(&arc)));
        arc
    }

    /// Huỷ ghi một mục — gọi sau khi metadata tương ứng vừa thay đổi.
    pub fn invalidate(&self, key: &K) {
        self.inner.lock().expect("khóa cache metadata").remove(key);
    }
}

/// Metadata nóng của hệ thống: quyền người dùng, schema bảng và bí mật CSRF.
pub struct MetaCache {
    /// Quyền toàn cục theo user id — nguồn: `user_roles` + `role_permissions`.
    perms: TtlCache<Uuid, HashSet<String>>,
    /// Schema bảng theo table id — nguồn: `db_tables` + `fields`.
    schemas: TtlCache<Uuid, TableSchema>,
    /// Bí mật CSRF của phiên còn sống, theo token-hash của cookie (G11).
    guards: TtlCache<String, crate::csrf::SessionGuard>,
}

impl Default for MetaCache {
    fn default() -> Self {
        MetaCache {
            perms: TtlCache::new(META_TTL),
            schemas: TtlCache::new(META_TTL),
            guards: TtlCache::new(META_TTL),
        }
    }
}

impl MetaCache {
    /// Quyền toàn cục của một người dùng, có TTL; ai đổi vai thì gọi
    /// [`MetaCache::invalidate_permissions`] để hiệu lực ngay lập tức.
    pub async fn permissions(
        &self,
        pool: &PgPool,
        user_id: Uuid,
    ) -> anyhow::Result<HashSet<String>> {
        if let Some(hit) = self.perms.get(&user_id) {
            return Ok((*hit).clone());
        }
        let perms = crate::authz::load_permissions(pool, user_id).await?;
        self.perms.insert(user_id, perms.clone());
        Ok(perms)
    }

    pub fn invalidate_permissions(&self, user_id: Uuid) {
        self.perms.invalidate(&user_id);
    }

    /// Bí mật CSRF gắn với một cookie phiên; phiên đã đăng xuất / hết hạn
    /// không có trong cache (tra DB mỗi lần cũng rẻ, nhưng đây là đường nóng
    /// của mọi thao tác ghi từ trình duyệt).
    pub async fn session_guard(
        &self,
        pool: &PgPool,
        token_hash: &str,
    ) -> Result<Option<crate::csrf::SessionGuard>, AppError> {
        if let Some(hit) = self.guards.get(&token_hash.to_owned()) {
            return Ok(Some((*hit).clone()));
        }
        match crate::csrf::load_session_guard(pool, token_hash).await? {
            Some(g) => {
                let g2 = g.clone();
                self.guards.insert(token_hash.to_owned(), g);
                Ok(Some(g2))
            }
            None => Ok(None),
        }
    }

    /// Hủy bí mật CSRF khi phiên bị đăng xuất / thu hồi.
    pub fn invalidate_session_guard(&self, token_hash: &str) {
        self.guards.invalidate(&token_hash.to_owned());
    }

    /// Schema bảng, có TTL; mọi thay đổi cấu trúc phải huỷ ghi mục này.
    pub async fn schema(
        &self,
        pool: &PgPool,
        table_id: Uuid,
    ) -> Result<Option<Arc<TableSchema>>, AppError> {
        if let Some(hit) = self.schemas.get(&table_id) {
            return Ok(Some(hit));
        }
        match data::load_schema(pool, table_id).await? {
            Some(schema) => Ok(Some(self.schemas.insert(table_id, schema))),
            None => Ok(None),
        }
    }

    pub fn invalidate_schema(&self, table_id: Uuid) {
        self.schemas.invalidate(&table_id);
    }
}

// ---------- ETag ----------

/// So khớp header `If-None-Match` với một ETag: hỗ trợ danh sách phân cách
/// dấu phẩy, dạng weak `W/"..."` và `*` (khớp mọi thứ) theo RFC 7232.
pub fn etag_matches(inm: Option<&str>, etag: &str) -> bool {
    let Some(inm) = inm else {
        return false;
    };
    if inm.trim() == "*" {
        return true;
    }
    inm.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == etag || candidate == format!("W/{etag}")
    })
}

/// ETag mạnh dạng `"..."` từ nội dung — dùng checksum sha256 của blob.
pub fn content_etag(checksum: &str) -> String {
    format!("\"{checksum}\"")
}

/// Chèn ETag + Cache-Control và trả 304 khi client còn bản hợp lệ.
/// Dùng cho blob (preview, thumbnail, tải xuống): cùng checksum là cùng byte.
pub fn respond_with_etag(
    headers: &HeaderMap,
    checksum: &str,
    cache_control: &str,
) -> Option<Response> {
    let etag = content_etag(checksum);
    let inm = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());
    if etag_matches(inm, &etag) {
        return Some(
            Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, &etag)
                .header(header::CACHE_CONTROL, cache_control)
                .body(axum::body::Body::empty())
                .expect("phản hồi 304 hợp lệ"),
        );
    }
    None
}

/// Gắn ETag + Cache-Control lên một phản hồi 200 (chưa trả về client).
pub fn apply_etag(res: &mut Response, etag: &str, cache_control: &str) {
    let headers = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(cache_control) {
        headers.insert(header::CACHE_CONTROL, v);
    }
}

/// Middleware cho `/static`: ETag mạnh ghép từ Last-Modified + Content-Length
/// (hai header `ServeDir` luôn đặt), trả 304 khi client gửi `If-None-Match`
/// khớp, và kèm `Cache-Control` công khai cho tài nguyên phiên bản hoá.
/// Tệp tĩnh chỉ đổi khi deploy lại binary — cache một ngày là an toàn.
pub async fn static_etag(req: Request, next: Next) -> Response {
    let inm = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut res = next.run(req).await;
    if res.status() != StatusCode::OK {
        return res;
    }
    let Some(last_modified) = res
        .headers()
        .get(header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    else {
        return res;
    };
    let length = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    // ETag từ mtime + kích thước: hai tệp khác nhau khó trùng cả hai giá trị.
    let mut hasher = Sha256::new();
    hasher.update(last_modified.as_bytes());
    hasher.update(length.as_bytes());
    let etag = format!("\"{:x}\"", hasher.finalize());
    // no-cache + ETag: trình duyệt luôn kiểm tra lại — sau mỗi lần deploy CSS/JS
// mới phục vụ ngay, không giữ bản cũ cả ngày; không đổi thì trả 304 nhẹ.
    let cache_control = "no-cache";
    if etag_matches(inm.as_deref(), &etag) {
        let mut not_modified = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .body(axum::body::Body::empty())
            .expect("phản hồi 304 hợp lệ");
        apply_etag(&mut not_modified, &etag, cache_control);
        return not_modified;
    }
    apply_etag(&mut res, &etag, cache_control);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_cache_hit_then_expire() {
        let cache: TtlCache<Uuid, u32> = TtlCache::new(Duration::from_millis(40));
        let key = Uuid::new_v4();
        assert!(cache.get(&key).is_none(), "chưa ghi thì phải miss");
        cache.insert(key, 7);
        assert_eq!(*cache.get(&key).expect("vừa ghi phải hit"), 7);
        std::thread::sleep(Duration::from_millis(60));
        assert!(cache.get(&key).is_none(), "hết TTL phải miss");
    }

    #[test]
    fn ttl_cache_invalidate_drops_entry() {
        let cache: TtlCache<String, &'static str> = TtlCache::new(Duration::from_secs(60));
        let key = "token-hash".to_owned();
        cache.insert(key.clone(), "sẵn");
        cache.invalidate(&key);
        assert!(cache.get(&key).is_none(), "huỷ ghi xong không được hit");
    }

    #[test]
    fn etag_matches_list_weak_and_star() {
        let etag = "\"abc123\"";
        assert!(etag_matches(Some("\"abc123\""), etag));
        assert!(etag_matches(Some("W/\"abc123\""), etag));
        assert!(etag_matches(Some("\"zzz\", \"abc123\""), etag));
        assert!(etag_matches(Some("*"), etag));
        assert!(!etag_matches(Some("\"zzz\""), etag));
        assert!(!etag_matches(None, etag), "không có header thì không khớp");
    }

    #[test]
    fn content_etag_is_quoted_strong() {
        assert_eq!(content_etag("deadbeef"), "\"deadbeef\"");
    }

    #[test]
    fn respond_with_etag_returns_304_only_on_match() {
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, "\"ff\"".parse().unwrap());
        assert!(respond_with_etag(&headers, "ff", "private").is_some());
        assert!(respond_with_etag(&headers, "00", "private").is_none());
    }
}
