//! Trạng thái ứng dụng dùng chung cho mọi handler.

use std::sync::Arc;

use crate::cache::MetaCache;
use crate::config::Config;
use crate::files::FileStore;
use crate::ratelimit::RateLimiter;
use crate::realtime::Hub;
use crate::web_docs::DocCache;

#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    pub config: Arc<Config>,
    pub rate_limiter: Arc<RateLimiter>,
    /// Kho tệp dùng chung (local hoặc S3) của G5.
    pub files: Arc<FileStore>,
    /// Kênh SSE theo view của G7: presence và đẩy thay đổi bản ghi.
    pub hub: Arc<Hub>,
    /// Cache trong process cho metadata nóng (quyền, schema bảng) của G10.
    pub meta: Arc<MetaCache>,
    /// Replica CRDT server của các tài liệu thường đang soạn (G15).
    pub docs: Arc<DocCache>,
}
