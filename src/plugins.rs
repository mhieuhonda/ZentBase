//! G19 — plugin backend: entry cấu hình trỏ binary / script có sẵn trên máy
//! chủ, chạy trong worker nền, không tải động từ mạng.
//!
//! Mỗi plugin có một tài khoản API riêng (`plugin-<tên>`, ẩn khỏi trang quản
//! trị), một vai riêng (`plugin:<tên>`) với đúng những quyền chủ hệ thống
//! cấp, và audit entry riêng trên mỗi lần chạy. Token xoay mỗi lần khởi động
//! và chỉ tồn tại trong bộ nhớ tiến trình — không ai đăng nhập được bằng tài
//! khoản này. Plugin chậm hoặc treo chỉ làm worker chờ đến hết trần thời gian
//! rồi kết thúc tiến trình; trang web không bao giờ nằm trên đường chạy.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, Access, CurrentUser, PluginManage};
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, PluginRunsView, PluginView, PluginsTemplate};

/// Token plaintext của từng plugin, sinh lúc provisioning và chỉ dùng để
/// nhúng vào môi trường tiến trình con; DB giữ duy nhất SHA-256.
static TOKENS: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Chu kỳ quét worker: một plugin chờ đủ lâu được nhận trong ~5 giây.
const ROUND_SECS: u64 = 5;
/// Giữ mỗi luồng stdout / stderr tối đa bao nhiêu ký tự trong nhật ký chạy.
const OUTPUT_CLIP: usize = 8000;

// ---------- provisioning ----------

/// Dựng tài khoản + vai + token cho từng plugin khai báo, tắt những hàng DB
/// không còn trong cấu hình, dọn lần chạy bị đứt giữa chừng vì khởi động lại.
/// Chạy một lần trước khi worker nhận việc.
pub async fn provision(state: &AppState) -> anyhow::Result<()> {
    // Khởi động lại giữa một lần chạy: hàng running là mồ côi — đánh dấu failed.
    sqlx::query(
        "update plugin_runs set status = 'failed',
             stderr = coalesce(stderr, '') || 'tiến trình server khởi động lại giữa lần chạy',
             finished_at = now()
         where status = 'running'",
    )
    .execute(&state.pool)
    .await?;
    let mut tokens = HashMap::new();
    for decl in &state.config.plugins {
        let plugin_id: Uuid = sqlx::query_scalar(
            "insert into plugins (name, command, args, interval_secs, timeout_secs, write)
             values ($1, $2, $3::jsonb, $4, $5, $6)
             on conflict (name) do update set
                 command = excluded.command,
                 args = excluded.args,
                 interval_secs = excluded.interval_secs,
                 timeout_secs = excluded.timeout_secs,
                 write = excluded.write,
                 -- V2-24: không đè is_active — admin đã tắt plugin thì deploy
                 -- sau không tự bật lại (plugin write=true chạy lại).
                 is_active = plugins.is_active
             returning id",
        )
        .bind(&decl.name)
        .bind(&decl.command)
        .bind(serde_json::to_string(&decl.args)?)
        .bind(decl.interval_secs)
        .bind(decl.timeout_secs)
        .bind(decl.write)
        .fetch_one(&state.pool)
        .await?;
        let user_id = ensure_service_user(state, &decl.name).await?;
        sqlx::query_scalar::<_, Uuid>(
            "insert into roles (key, name, is_system) values ($1, $2, false)
             on conflict (key) do update set name = excluded.name
             returning id",
        )
        .bind(format!("plugin:{}", decl.name))
        .bind(format!("Plugin {}", decl.name))
        .fetch_one(&state.pool)
        .await?;
        sqlx::query(
            "insert into user_roles (user_id, role_id)
                     select $1, id from roles where key = $2
                     on conflict do nothing",
        )
        .bind(user_id)
        .bind(format!("plugin:{}", decl.name))
        .execute(&state.pool)
        .await?;
        // Xoay token mỗi lần khởi động: token cũ của plugin tự vô hiệu.
        sqlx::query(
            "update api_tokens set revoked_at = now() where user_id = $1 and revoked_at is null",
        )
        .bind(user_id)
        .execute(&state.pool)
        .await?;
        // Token plugin có hạn (mặc định 30 ngày theo TOKEN_DEFAULT_DAYS) —
        // xoay mỗi restart nên 30 ngày dư sức; không còn token "vĩnh viễn"
        // tích tụ trong api_tokens (V2-24 / V2-8).
        let (trow, token) = crate::api_tokens::create_token(
            &state.pool,
            user_id,
            &format!("plugin auto: {}", decl.name),
            decl.write,
            Some(crate::api_tokens::TOKEN_DEFAULT_DAYS),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        sqlx::query("update plugins set user_id = $2, token_id = $3 where id = $1")
            .bind(plugin_id)
            .bind(user_id)
            .bind(trow.id)
            .execute(&state.pool)
            .await?;
        tokens.insert(decl.name.clone(), token);
        let _ = audit(
            &state.pool,
            Some(user_id),
            "plugin.provision",
            &decl.name,
            json!({ "command": decl.command, "write": decl.write }),
            None,
        )
        .await;
    }
    let names: Vec<String> = state
        .config
        .plugins
        .iter()
        .map(|d| d.name.clone())
        .collect();
    sqlx::query("update plugins set is_active = false where is_active and name <> all($1)")
        .bind(&names)
        .execute(&state.pool)
        .await?;
    let _ = TOKENS.set(tokens);
    Ok(())
}

/// Tài khoản service của plugin: username `plugin-<tên>`, mật khẩu là giá trị
/// ngẫu nhiên không ai giữ (không đăng nhập được), cờ is_service để ẩn khỏi
/// mọi danh sách người dùng. Trùng username người thật thì từ chối khởi động.
async fn ensure_service_user(state: &AppState, name: &str) -> anyhow::Result<Uuid> {
    let username = format!("plugin-{name}");
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    let password_hash =
        crate::auth::hash_password(&hex(&secret)).map_err(|e| anyhow::anyhow!(e.0))?;
    let email = format!("{username}@plugins.zentbase.local");
    sqlx::query(
        "insert into users (username, email, display_name, password_hash, is_service)
         values ($1, $2, $3, $4, true)
         on conflict (username) do update set is_service = true, is_active = true
         where users.is_service",
    )
    .bind(&username)
    .bind(&email)
    .bind(format!("Plugin {name}"))
    .bind(&password_hash)
    .execute(&state.pool)
    .await?;
    let row: (Uuid, bool) = sqlx::query_as("select id, is_service from users where username = $1")
        .bind(&username)
        .fetch_one(&state.pool)
        .await?;
    if !row.1 {
        anyhow::bail!(
            "không dựng được tài khoản cho plugin {name}: username {username} đã thuộc người dùng thật"
        );
    }
    Ok(row.0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- worker ----------

#[derive(sqlx::FromRow, Clone)]
struct DueRow {
    id: Uuid,
    name: String,
    command: String,
    args: Value,
    timeout_secs: i32,
    user_id: Option<Uuid>,
}

/// Vòng quét plugin đến hạn: nhận việc bằng cách hẹn lần chạy kế tiếp ngay
/// trong một UPDATE (hai worker không nhận trùng), rồi giao mỗi plugin cho
/// một task riêng — plugin này treo không giữ plugin khác.
pub async fn plugin_loop(state: AppState) {
    loop {
        tokio::time::sleep(Duration::from_secs(ROUND_SECS)).await;
        let due: Vec<DueRow> = match sqlx::query_as(
            "update plugins p set next_run_at = now() + make_interval(secs => p.interval_secs)
             where p.is_active and p.next_run_at <= now()
               and not exists (
                   select 1 from plugin_runs r
                   where r.plugin_id = p.id and r.status = 'running'
               )
             returning p.id, p.name, p.command, p.args, p.timeout_secs, p.user_id",
        )
        .fetch_all(&state.pool)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(%e, "vòng quét plugin lỗi");
                continue;
            }
        };
        for row in due {
            let Some(token) = TOKENS.get().and_then(|t| t.get(&row.name).cloned()) else {
                tracing::warn!(plugin = %row.name, "plugin không có token — provisioning lỗi?");
                continue;
            };
            // 3.13: ghi hàng plugin_runs 'running' NGAY TRƯỚC khi spawn —
            // trước đây INSERT nằm trong task nên vòng quét kế (5 giây) rơi
            // vào window trống và claim lần hai: plugin write=true chạy đôi.
            let run_id: Uuid = match sqlx::query_scalar(
                "insert into plugin_runs (plugin_id) values ($1) returning id",
            )
            .bind(row.id)
            .fetch_one(&state.pool)
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!(%e, plugin = %row.name, "không ghi được plugin_runs");
                    continue;
                }
            };
            tokio::spawn(run_one_guarded(state.clone(), row, token, run_id));
        }
    }
}

/// Vỏ bọc panic-an-toàn quanh run_one: task bị spawn mà panic thì hàng
/// plugin_runs 'running' kẹt vĩnh viễn (vòng quét không bao giờ nhận lại
/// plugin đó). Bắt unwind ở đây để đánh dấu failed và vòng sau chạy tiếp.
async fn run_one_guarded(state: AppState, row: DueRow, token: String, run_id: Uuid) {
    use futures_util::FutureExt;
    let state2 = state.clone();
    let row2 = row.clone();
    let result = std::panic::AssertUnwindSafe(run_one(state, row, token, run_id))
        .catch_unwind()
        .await;
    if let Err(panic) = result {
        let why = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic không rõ nguyên nhân".into());
        let _ = sqlx::query(
            "update plugin_runs set status = 'failed',
                 stderr = coalesce(stderr, '') || $2, finished_at = now()
             where plugin_id = $1 and status = 'running'",
        )
        .bind(row2.id)
        .bind(format!("worker panic giữa lần chạy: {why}"))
        .execute(&state2.pool)
        .await;
        tracing::error!(plugin = %row2.name, %why, "run_one panic");
    }
}

/// Chạy một plugin: ghi nhật ký running, spawn tiến trình với token trong môi
/// trường, chặn đúng trần thời gian, ghi kết quả + audit entry của chính plugin.
async fn run_one(state: AppState, row: DueRow, token: String, run_id: Uuid) {
    let args: Vec<String> = serde_json::from_value(row.args.clone()).unwrap_or_default();
    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(&row.command);
    cmd.args(&args)
        // Plugin không được thừa kế môi trường của tiến trình chính (DSN, khoá…):
        // xoá sạch rồi chỉ cấp PATH tối thiểu và các biến ZENTBASE_* bên dưới.
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("ZENTBASE_URL", &state.config.public_url)
        .env("ZENTBASE_TOKEN", &token)
        .env("ZENTBASE_PLUGIN", &row.name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Đọc stdout/stderr có trần: plugin nói nhiều không được phép ăn RAM của
    // server. Quá trần thì phần thừa bị bỏ, tiến trình vẫn chạy tới hết giờ.
    const OUTPUT_HARD_CAP: usize = 1 << 20; // 1 MB mỗi luồng
    async fn read_capped(mut r: impl tokio::io::AsyncRead + Unpin) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 8192];
        let mut out: Vec<u8> = vec![];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.len() < OUTPUT_HARD_CAP {
                        let take = (OUTPUT_HARD_CAP - out.len()).min(n);
                        out.extend_from_slice(&buf[..take]);
                    }
                    // Đọc tiếp để không làm kẹt pipe, chỉ bỏ phần thừa.
                }
            }
        }
        String::from_utf8_lossy(&out).to_string()
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let spawn_res = cmd.spawn();
    let (status, exit_code, stdout, stderr) = match spawn_res {
        Err(e) => (
            "failed",
            None,
            String::new(),
            format!("không khởi động được tiến trình: {e}"),
        ),
        Ok(mut child) => {
            let mut out_h = child.stdout.take();
            let mut err_h = child.stderr.take();
            let reader = async move {
                let (o, e) = tokio::join!(
                    async {
                        match out_h.as_mut() {
                            Some(h) => read_capped(h).await,
                            None => String::new(),
                        }
                    },
                    async {
                        match err_h.as_mut() {
                            Some(h) => read_capped(h).await,
                            None => String::new(),
                        }
                    }
                );
                (o, e)
            };
            // Chờ tiến trình với trần thời gian. Hết trần: SIGKILL tường minh
            // ngay tại đây — kill_on_drop không đủ vì `child` vẫn đang được
            // giữ sống bởi future wait (đã bị huỷ nhưng chưa drop xong), và
            // reader sau đó cũng chờ pipe đóng vĩnh viễn nếu tiến trình sống.
            let waited = tokio::time::timeout(
                Duration::from_secs(row.timeout_secs.max(1) as u64),
                child.wait(),
            )
            .await;
            match waited {
                // Hết trần: giết tiến trình, chờ reader gom nốt phần đã ghi
                // (pipe đóng khi tiến trình chết) — có trần dự phòng để không
                // treo vĩnh viễn nếu pipe bị tiến trình cháu giữ.
                Err(_) => {
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(Duration::from_secs(5), reader).await;
                    (
                        "timeout",
                        None,
                        String::new(),
                        "vượt quá trần thời gian chạy, worker đã kết thúc tiến trình".to_owned(),
                    )
                }
                Ok(Err(e2)) => {
                    let (o, _e) = reader.await;
                    ("failed", None, o, format!("lỗi chờ tiến trình: {e2}"))
                }
                Ok(Ok(st)) => {
                    let (o, e) = reader.await;
                    (
                        if st.success() { "done" } else { "failed" },
                        st.code(),
                        o,
                        e,
                    )
                }
            }
        }
    };
    let dur_ms = started.elapsed().as_millis() as i64;
    if let Err(e) = sqlx::query(
        "update plugin_runs
         set status = $2, exit_code = $3, stdout = $4, stderr = $5, finished_at = now()
         where id = $1",
    )
    .bind(run_id)
    .bind(status)
    .bind(exit_code)
    .bind(clip(&stdout, OUTPUT_CLIP))
    .bind(clip(&stderr, OUTPUT_CLIP))
    .execute(&state.pool)
    .await
    {
        tracing::warn!(%e, plugin = %row.name, "không cập nhật được kết quả chạy");
    }
    let _ = audit(
        &state.pool,
        row.user_id,
        "plugin.run",
        &row.name,
        json!({ "run_id": run_id, "status": status, "exit_code": exit_code, "duration_ms": dur_ms }),
        None,
    )
    .await;
    if status == "timeout" {
        tracing::warn!(plugin = %row.name, "plugin vượt trần thời gian");
    }
}

/// Cắt chuỗi tại ranh giới ký tự, giữ tối đa `max` ký tự.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

// ---------- dữ liệu trang ----------

#[derive(sqlx::FromRow)]
struct PluginRow {
    id: Uuid,
    name: String,
    command: String,
    interval_secs: i32,
    timeout_secs: i32,
    write: bool,
    is_active: bool,
}

async fn plugin_views(state: &AppState) -> Result<Vec<PluginView>, AppError> {
    let rows: Vec<PluginRow> = sqlx::query_as(
        "select id, name, command, interval_secs, timeout_secs, write, is_active
         from plugins order by created_at",
    )
    .fetch_all(&state.pool)
    .await?;
    let mut views = Vec::new();
    for r in rows {
        let perms: Vec<String> = sqlx::query_scalar(
            "select p.key from role_permissions rp
             join roles r on r.id = rp.role_id
             join permissions p on p.id = rp.permission_id
             where r.key = $1 order by p.key",
        )
        .bind(format!("plugin:{}", r.name))
        .fetch_all(&state.pool)
        .await?;
        let last: Option<(String, Option<i32>, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "select status, exit_code, started_at from plugin_runs
             where plugin_id = $1 order by started_at desc limit 1",
        )
        .bind(r.id)
        .fetch_optional(&state.pool)
        .await?;
        views.push(PluginView {
            scope_label: if r.write {
                "đọc + ghi"
            } else {
                "chỉ đọc"
            }
            .to_string(),
            write: r.write,
            name: r.name.clone(),
            command: r.command,
            interval_secs: r.interval_secs,
            timeout_secs: r.timeout_secs,
            is_active: r.is_active,
            account: format!("plugin-{}", r.name),
            permissions: perms,
            all_permissions: authz::ALL_PERMISSIONS.to_vec(),
            last_status: last.as_ref().map(|l| l.0.clone()).unwrap_or_default(),
            last_exit: last
                .as_ref()
                .and_then(|l| l.1)
                .map(|c| c.to_string())
                .unwrap_or_default(),
            last_run: last.map(|l| fmt_time(l.2)).unwrap_or_default(),
        });
    }
    Ok(views)
}

fn fmt_time(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%d/%m %H:%M:%S").to_string()
}

/// Một dòng lịch sử chạy: plugin, trạng thái, exit, lúc bắt đầu, lúc xong.
type RunRowTuple = (
    String,
    String,
    Option<i32>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// Một dòng lịch sử chạy đầy đủ cho REST: kèm stdout / stderr.
type RunDetailTuple = (
    String,
    Option<i32>,
    Option<String>,
    Option<String>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
);

async fn run_views(state: &AppState, limit: i64) -> Result<Vec<PluginRunsView>, AppError> {
    let rows: Vec<RunRowTuple> = sqlx::query_as(
        "select p.name, r.status, r.exit_code, r.started_at, r.finished_at
         from plugin_runs r join plugins p on p.id = r.plugin_id
         order by r.started_at desc limit $1",
    )
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, status, exit_code, started, finished)| {
            let dur_ms = finished
                .map(|f| (f - started).num_milliseconds())
                .unwrap_or(0);
            PluginRunsView {
                name,
                status,
                exit_code: exit_code.map(|c| c.to_string()).unwrap_or_default(),
                started: fmt_time(started),
                dur_ms: dur_ms.to_string(),
            }
        })
        .collect())
}

// ---------- trang quản trị ----------

#[derive(serde::Deserialize, Default)]
pub struct PageQuery {
    /// Mã flash qua query string sau khi chuyển hướng từ form (saved / queued…).
    pub ok: Option<String>,
}

pub async fn page(
    State(state): State<AppState>,
    current: Access<PluginManage>,
    axum::extract::Query(q): axum::extract::Query<PageQuery>,
) -> Result<Response, AppError> {
    let plugins = plugin_views(&state).await?;
    let runs = run_views(&state, 20).await?;
    Ok(HtmlTemplate(PluginsTemplate {
        user: crate::routes::user_view(&current.current),
        ui_custom: state.config.ui.is_custom(),
        plugins,
        runs,
        error: String::new(),
        ok: q.ok.unwrap_or_default(),
    })
    .into_response())
}

/// POST /app/plugins/{name}/toggle — lật bật/tắt runtime; cấu hình vẫn của chủ hệ thống.
pub async fn toggle_submit(
    State(state): State<AppState>,
    current: Access<PluginManage>,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    // Lật ngay trong UPDATE…RETURNING — không đọc-ghi hai bước.
    let flipped: Option<bool> = sqlx::query_scalar(
        "update plugins set is_active = not is_active where name = $1 returning is_active",
    )
    .bind(&name)
    .fetch_optional(&state.pool)
    .await?;
    let Some(active) = flipped else {
        return Ok(redirect_plugins("err_name"));
    };
    let _ = audit(
        &state.pool,
        Some(current.current.user.id),
        "plugin.toggle",
        &name,
        json!({ "is_active": active }),
        None,
    )
    .await;
    Ok(redirect_plugins("saved"))
}

async fn set_active(state: &AppState, name: &str, active: bool) -> Result<bool, AppError> {
    let res = sqlx::query("update plugins set is_active = $2 where name = $1")
        .bind(name)
        .bind(active)
        .execute(&state.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// Cấp lại bộ quyền cho vai `plugin:<tên>`; trả false khi có quyền lạ.
async fn grant_permissions(
    state: &AppState,
    name: &str,
    perms: &[String],
) -> Result<bool, AppError> {
    if perms
        .iter()
        .any(|p| !authz::ALL_PERMISSIONS.contains(&p.as_str()))
    {
        return Ok(false);
    }
    let role = format!("plugin:{name}");
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "delete from role_permissions rp using roles r where rp.role_id = r.id and r.key = $1",
    )
    .bind(&role)
    .execute(&mut *tx)
    .await?;
    if !perms.is_empty() {
        sqlx::query(
            "insert into role_permissions (role_id, permission_id)
             select r.id, p.id from roles r, permissions p
             where r.key = $1 and p.key = any($2)
             on conflict do nothing",
        )
        .bind(&role)
        .bind(perms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    // Huỷ cache quyền của đúng tài khoản plugin này — người dùng thường không
    // giữ vai plugin nên không đụng cache của ai khác.
    if let Some(uid) = sqlx::query_scalar::<_, Uuid>("select user_id from plugins where name = $1")
        .bind(name)
        .fetch_optional(&state.pool)
        .await?
    {
        state.meta.invalidate_permissions(uid);
    }
    Ok(true)
}

/// POST /app/plugins/{name}/permissions — cấp lại bộ quyền cho vai của plugin.
/// Đọc RawForm rồi gộp khoá lặp tên bằng tay: axum::Form (serde_urlencoded)
/// không gộp được các ô tích trùng tên — bài học G14 của web_chat.
pub async fn permissions_submit(
    State(state): State<AppState>,
    current: Access<PluginManage>,
    Path(name): Path<String>,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let perms: Vec<String> = form_urlencoded::parse(raw.as_ref())
        .filter(|(k, _)| k == "perms")
        .map(|(_, v)| v.into_owned())
        .collect();
    if !grant_permissions(&state, &name, &perms).await? {
        return Ok(redirect_plugins("err_perm"));
    }
    let _ = audit(
        &state.pool,
        Some(current.current.user.id),
        "plugin.permissions",
        &name,
        json!({ "permissions": perms }),
        None,
    )
    .await;
    Ok(redirect_plugins("saved"))
}

/// POST /app/plugins/{name}/run — hẹn chạy ngay, worker nhận trong ~5 giây.
pub async fn run_now_submit(
    State(state): State<AppState>,
    current: Access<PluginManage>,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    if !queue_run(&state, &name).await? {
        return Ok(redirect_plugins("err_name"));
    }
    let _ = audit(
        &state.pool,
        Some(current.current.user.id),
        "plugin.run_now",
        &name,
        json!({}),
        None,
    )
    .await;
    Ok(redirect_plugins("queued"))
}

async fn queue_run(state: &AppState, name: &str) -> Result<bool, AppError> {
    let res = sqlx::query("update plugins set next_run_at = now() where name = $1 and is_active")
        .bind(name)
        .execute(&state.pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

fn redirect_plugins(code: &str) -> Response {
    Redirect::to(&format!("/app/plugins?ok={code}")).into_response()
}

// ---------- REST ----------

/// GET /api/v1/plugins — trạng thái từng plugin backend + lần chạy cuối.
pub async fn list_api(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    if !require_manage(&state, &current).await {
        return Ok(forbidden_json());
    }
    let plugins = plugin_views(&state).await?;
    let items: Vec<Value> = plugins
        .iter()
        .map(|p| {
            json!({
                "name": p.name,
                "command": p.command,
                "interval_secs": p.interval_secs,
                "timeout_secs": p.timeout_secs,
                "scopes": if p.write { json!(["read", "write"]) } else { json!(["read"]) },
                "is_active": p.is_active,
                "account": p.account,
                "permissions": p.permissions,
                "last_run": {
                    "status": if p.last_status.is_empty() { Value::Null } else { json!(p.last_status) },
                    "exit_code": if p.last_exit.is_empty() { Value::Null } else { json!(p.last_exit) },
                    "at": p.last_run,
                },
            })
        })
        .collect();
    Ok((StatusCode::OK, Json(json!({ "plugins": items }))).into_response())
}

/// GET /api/v1/plugins/{name}/runs — nhật ký chạy gần nhất của một plugin.
pub async fn runs_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    if !require_manage(&state, &current).await {
        return Ok(forbidden_json());
    }
    let rows: Vec<RunDetailTuple> = sqlx::query_as(
        "select r.status, r.exit_code, r.stdout, r.stderr, r.started_at, r.finished_at
         from plugin_runs r join plugins p on p.id = r.plugin_id
         where p.name = $1 order by r.started_at desc limit 20",
    )
    .bind(&name)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(status, exit_code, stdout, stderr, started, finished)| {
            json!({
                "status": status,
                "exit_code": exit_code,
                "stdout": stdout,
                "stderr": stderr,
                "started_at": started.to_rfc3339(),
                "finished_at": finished.map(|f| f.to_rfc3339()),
            })
        })
        .collect();
    Ok((StatusCode::OK, Json(json!({ "runs": items }))).into_response())
}

#[derive(serde::Deserialize)]
pub struct PatchBody {
    pub is_active: Option<bool>,
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
}

/// PATCH /api/v1/plugins/{name} — bật/tắt hoặc cấp lại bộ quyền.
pub async fn patch_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<PatchBody>,
) -> Result<Response, AppError> {
    if !require_manage(&state, &current).await {
        return Ok(forbidden_json());
    }
    if let Some(perms) = &body.permissions {
        if !grant_permissions(&state, &name, perms).await? {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "có quyền không tồn tại trong danh sách" })),
            )
                .into_response());
        }
        let _ = audit(
            &state.pool,
            Some(current.user.id),
            "plugin.permissions",
            &name,
            json!({ "permissions": perms, "via": "api" }),
            None,
        )
        .await;
    }
    if let Some(active) = body.is_active {
        if !set_active(&state, &name, active).await? {
            return Ok((
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "không có plugin với tên này" })),
            )
                .into_response());
        }
        let _ = audit(
            &state.pool,
            Some(current.user.id),
            "plugin.toggle",
            &name,
            json!({ "is_active": active, "via": "api" }),
            None,
        )
        .await;
    }
    Ok((StatusCode::OK, Json(json!({ "ok": true }))).into_response())
}

/// POST /api/v1/plugins/{name}/run — hẹn chạy ngay, trả 202.
pub async fn run_now_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    if !require_manage(&state, &current).await {
        return Ok(forbidden_json());
    }
    if !queue_run(&state, &name).await? {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có plugin đang bật với tên này" })),
        )
            .into_response());
    }
    let _ = audit(
        &state.pool,
        Some(current.user.id),
        "plugin.run_now",
        &name,
        json!({ "via": "api" }),
        None,
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(json!({ "queued": true }))).into_response())
}

/// Chặn tại chỗ kèm audit — REST trả JSON 403, không dùng trang 403 của web.
async fn require_manage(state: &AppState, current: &CurrentUser) -> bool {
    if current.can(authz::PLUGIN_MANAGE) {
        return true;
    }
    let _ = audit(
        &state.pool,
        Some(current.user.id),
        "access.denied",
        "/api/v1/plugins",
        json!({ "required": authz::PLUGIN_MANAGE }),
        None,
    )
    .await;
    false
}

fn forbidden_json() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "cần quyền quản lý plugin" })),
    )
        .into_response()
}

/// REST /api/v1/plugins của G19.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/plugins", get(list_api))
        .route("/api/v1/plugins/{name}/runs", get(runs_api))
        .route("/api/v1/plugins/{name}", patch(patch_api))
        .route("/api/v1/plugins/{name}/run", post(run_now_api))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_giu_ranh_gioi_ky_tu() {
        assert_eq!(clip("abcdef", 10), "abcdef");
        let long = "ấbcd".repeat(40);
        let clipped = clip(&long, 10);
        assert_eq!(clipped.chars().count(), 11);
        assert!(clipped.ends_with('…'));
    }
}
