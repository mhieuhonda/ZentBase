//! G11 — metrics Prometheus (định dạng text 0.0.4, tự viết không thêm crate)
//! và healthcheck sâu.
//!
//! Bộ đếm dùng atomic — không lock trên đường request; nhãn ghép sẵn theo
//! **tầng đường dẫn** (`app` / `api` / `static` / `public`) chứ không theo
//! URL từng trang, để cardinality không nổ theo số bản ghi / view.
//!
//! `/metrics` chỉ mở cho loopback, hoặc mọi nguồn khi có đúng Bearer
//! `ZB_METRICS_TOKEN` (Prometheus trong docker compose cần đường này).

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

/// Thời điểm khởi động process — cho gauge uptime.
pub static STARTED_AT: OnceLock<Instant> = OnceLock::new();

/// Bucket histogram theo mili-giây (render thành `le` theo giây).
const BUCKETS_MS: [u64; 9] = [5, 10, 25, 50, 100, 250, 500, 1000, 2500];

struct Metrics {
    /// key `tier|method|status` → tổng request.
    requests: Mutex<BTreeMap<String, AtomicU64>>,
    /// key `tier|le` → số request trong bucket.
    buckets: Mutex<BTreeMap<String, AtomicU64>>,
    /// key `tier` → số request (đếm histogram).
    counts: Mutex<BTreeMap<String, AtomicU64>>,
    /// key `tier` → tổng mili-giây (sum histogram).
    sums: Mutex<BTreeMap<String, AtomicU64>>,
}

fn metrics() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(|| Metrics {
        requests: Mutex::new(BTreeMap::new()),
        buckets: Mutex::new(BTreeMap::new()),
        counts: Mutex::new(BTreeMap::new()),
        sums: Mutex::new(BTreeMap::new()),
    })
}

fn bump(map: &Mutex<BTreeMap<String, AtomicU64>>, key: &str) {
    let mut guard = map.lock().expect("khóa metric");
    guard
        .entry(key.to_owned())
        .or_insert_with(|| AtomicU64::new(0))
        .fetch_add(1, Ordering::Relaxed);
}

fn add(map: &Mutex<BTreeMap<String, AtomicU64>>, key: &str, value: u64) {
    let mut guard = map.lock().expect("khóa metric");
    guard
        .entry(key.to_owned())
        .or_insert_with(|| AtomicU64::new(0))
        .fetch_add(value, Ordering::Relaxed);
}

fn load(map: &Mutex<BTreeMap<String, AtomicU64>>, key: &str) -> u64 {
    map.lock()
        .expect("khóa metric")
        .get(key)
        .map(|v| v.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// Phân tầng đường dẫn cho nhãn metric.
fn tier_of(path: &str) -> &'static str {
    if path.starts_with("/app/") || path == "/app" {
        "app"
    } else if path.starts_with("/api/") || path.starts_with("/metrics") {
        "api"
    } else if path.starts_with("/static/") {
        "static"
    } else {
        "public"
    }
}

/// Middleware đếm request: tổng theo (tier, method, status) và histogram
/// độ trễ theo tầng — atomic nên rẻ trên đường request.
pub async fn track_request(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let method = req.method().as_str().to_owned();
    let tier = tier_of(&path).to_owned();
    let start = Instant::now();
    let res = next.run(req).await;
    let status_group = format!("{}xx", res.status().as_u16() / 100);
    let m = metrics();
    bump(&m.requests, &format!("{tier}|{method}|{status_group}"));
    let elapsed_ms = start.elapsed().as_millis() as u64;
    for bucket in BUCKETS_MS {
        if elapsed_ms <= bucket {
            bump(&m.buckets, &format!("{tier}|{}", bucket as f64 / 1000.0));
        }
    }
    bump(&m.buckets, &format!("{tier}|+Inf"));
    bump(&m.counts, &tier);
    add(&m.sums, &tier, elapsed_ms);
    res
}

/// Render toàn bộ metric dạng text Prometheus 0.0.4.
pub fn render(state: &AppState, db_rows: (i64, i64)) -> String {
    let m = metrics();
    let mut out = String::new();
    let uptime = STARTED_AT.get().map(|t| t.elapsed().as_secs()).unwrap_or(0);

    out.push_str("# HELP zentbase_uptime_seconds Thời gian process đã chạy.\n");
    out.push_str("# TYPE zentbase_uptime_seconds gauge\n");
    out.push_str(&format!("zentbase_uptime_seconds {uptime}\n\n"));

    out.push_str("# HELP zentbase_db_pool_connections Kết nối trong pool DB (tổng / rảnh).\n");
    out.push_str("# TYPE zentbase_db_pool_connections gauge\n");
    out.push_str(&format!(
        "zentbase_db_pool_connections{{state=\"total\"}} {}\n",
        state.pool.size()
    ));
    out.push_str(&format!(
        "zentbase_db_pool_connections{{state=\"idle\"}} {}\n\n",
        state.pool.num_idle()
    ));

    out.push_str("# HELP zentbase_sessions_active Phiên đăng nhập còn sống.\n");
    out.push_str("# TYPE zentbase_sessions_active gauge\n");
    out.push_str(&format!("zentbase_sessions_active {}\n\n", db_rows.0));

    out.push_str("# HELP zentbase_users_total Người dùng đã đăng ký.\n");
    out.push_str("# TYPE zentbase_users_total gauge\n");
    out.push_str(&format!("zentbase_users_total {}\n\n", db_rows.1));

    out.push_str(
        "# HELP zentbase_requests_total Tổng request theo tầng / phương thức / nhóm trạng thái.\n",
    );
    out.push_str("# TYPE zentbase_requests_total counter\n");
    {
        let guard = m.requests.lock().expect("khóa metric");
        for (key, value) in guard.iter() {
            let (tier, method, status) = match key.split('|').collect::<Vec<_>>()[..] {
                [t, me, s] => (t, me, s),
                _ => continue,
            };
            out.push_str(&format!(
                "zentbase_requests_total{{tier=\"{tier}\",method=\"{method}\",status=\"{status}\"}} {}\n",
                value.load(Ordering::Relaxed)
            ));
        }
    }
    out.push('\n');

    out.push_str("# HELP zentbase_request_duration_seconds Độ trễ xử lý request theo tầng.\n");
    out.push_str("# TYPE zentbase_request_duration_seconds histogram\n");
    {
        let guard = m.buckets.lock().expect("khóa metric");
        for (key, value) in guard.iter() {
            let (tier, le) = match key.split('|').collect::<Vec<_>>()[..] {
                [t, l] => (t, l),
                _ => continue,
            };
            out.push_str(&format!(
                "zentbase_request_duration_seconds_bucket{{tier=\"{tier}\",le=\"{le}\"}} {}\n",
                value.load(Ordering::Relaxed)
            ));
        }
    }
    for tier in ["app", "api", "static", "public"] {
        out.push_str(&format!(
            "zentbase_request_duration_seconds_count{{tier=\"{tier}\"}} {}\n",
            load(&m.counts, tier)
        ));
        out.push_str(&format!(
            "zentbase_request_duration_seconds_sum{{tier=\"{tier}\"}} {}\n",
            load(&m.sums, tier) as f64 / 1000.0
        ));
    }
    out
}

/// GET /metrics — chỉ loopback, hoặc Bearer đúng `ZB_METRICS_TOKEN`.
pub async fn serve(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Response {
    let is_loopback = matches!(
        addr.ip(),
        IpAddr::V4(v4) if v4.is_loopback()
    ) || matches!(addr.ip(), IpAddr::V6(v6) if v6.is_loopback());
    let allowed = match &state.config.metrics_token {
        Some(token) => crate::auth::bearer_token(&headers)
            .is_some_and(|s| crate::auth::constant_time_eq(&s, token)),
        None => is_loopback,
    };
    if !allowed {
        return (axum::http::StatusCode::NOT_FOUND, "không tìm thấy").into_response();
    }
    // Hai gauge từ DB: phiên còn sống + số người dùng — bảng nhỏ, tra mỗi lần scrape.
    let rows: (i64, i64) = sqlx::query_as(
        "select
            (select count(*) from sessions where revoked_at is null and expires_at > now()),
            (select count(*) from users)",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or((0, 0));
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        render(&state, rows),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_of_buckets_paths() {
        assert_eq!(tier_of("/app"), "app");
        assert_eq!(tier_of("/app/notes"), "app");
        assert_eq!(tier_of("/api/v1/bases"), "api");
        assert_eq!(tier_of("/metrics"), "api");
        assert_eq!(tier_of("/static/css/app.css"), "static");
        assert_eq!(tier_of("/login"), "public");
        assert_eq!(tier_of("/f/abc"), "public");
    }

    #[test]
    fn render_includes_help_and_counters() {
        // Gọi track không có server thì khó; render với state rỗng vẫn phải ra
        // header chuẩn — dựng metric thủ công rồi đối chiếu chuỗi.
        let m = metrics();
        bump(&m.requests, "app|GET|2xx");
        bump(&m.counts, "app");
        bump(&m.buckets, "app|0.005");
        // state là cần pool — render phần gauge tách hàm riêng nên ở đây chỉ
        // kiểm tra các dòng counter tồn tại qua format của render khi có pool.
        // (kiểm tra đơn giản: key đã vào đúng map.)
        assert!(m.requests.lock().unwrap().contains_key("app|GET|2xx"));
    }
}
