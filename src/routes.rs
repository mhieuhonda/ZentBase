//! Định tuyến HTTP của ứng dụng.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::{ConnectInfo, Form, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::json;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

use crate::auth::{self, CurrentUser};
use crate::error::AppError;
use crate::ratelimit;
use crate::state::AppState;
use crate::templates::{
    AccountTemplate, DashboardTemplate, HtmlTemplate, LoginTemplate, NotFoundTemplate,
    RegisterTemplate, SessionView, UserView,
};

/// Giới hạn dò: tối đa 10 lần đăng nhập và 5 lần đăng ký mỗi 5 phút cho một IP.
const LOGIN_ATTEMPTS: usize = 10;
const REGISTER_ATTEMPTS: usize = 5;
const ATTEMPT_WINDOW: Duration = Duration::from_secs(300);

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/", get(root))
        .route("/login", get(login_page).post(login_submit))
        .route("/register", get(register_page).post(register_submit))
        .route("/logout", post(logout))
        .route("/logout-all", post(logout_all))
        .route("/app", get(dashboard))
        .route("/app/account", get(account))
        .nest_service("/static", ServeDir::new("static"))
        .fallback(not_found)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Healthcheck: phản ánh đúng trạng thái kết nối PostgreSQL.
async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let db_ok = sqlx::query("SELECT 1").execute(&state.pool).await.is_ok();
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({ "status": if db_ok { "ok" } else { "degraded" }, "database": db_ok })),
    )
}

/// Trang chủ: đã đăng nhập thì vào ứng dụng, chưa thì sang trang đăng nhập.
async fn root(State(state): State<AppState>, headers: HeaderMap) -> Redirect {
    let logged_in = auth::session_user(&state.pool, &headers, &state.config)
        .await
        .map(|found| found.is_some())
        .unwrap_or(false);
    if logged_in {
        Redirect::to("/app")
    } else {
        Redirect::to("/login")
    }
}

async fn login_page() -> impl IntoResponse {
    HtmlTemplate(LoginTemplate {
        error: String::new(),
    })
}

#[derive(Deserialize)]
struct LoginForm {
    identifier: String,
    password: String,
}

async fn login_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    if !state.rate_limiter.check(
        &ratelimit::action_key(addr.ip(), "login"),
        LOGIN_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            None,
            "auth.login_limited",
            "",
            json!({}),
            ip.as_deref(),
        )
        .await?;
        return Ok(status_page(
            StatusCode::TOO_MANY_REQUESTS,
            LoginTemplate {
                error: "Quá nhiều lần thử. Hãy đợi vài phút rồi đăng nhập lại.".into(),
            },
        ));
    }

    let identifier = form.identifier.trim().to_owned();
    let found = sqlx::query_as::<_, auth::LoginUserRow>(
        "select id, username, password_hash from users where (username = $1 or email = $1) and is_active",
    )
    .bind(&identifier)
    .fetch_optional(&state.pool)
    .await?;

    let Some(user) = found else {
        // Không tồn tại tài khoản: vẫn chạy một lần Argon2 để thời gian phản hồi như thường.
        auth::dummy_verify(&form.password);
        auth::audit(
            &state.pool,
            None,
            "auth.login_failed",
            &identifier,
            json!({ "reason": "unknown_account" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(login_error("Thông tin đăng nhập không đúng."));
    };

    if !auth::verify_password(&form.password, &user.password_hash) {
        auth::audit(
            &state.pool,
            Some(user.id),
            "auth.login_failed",
            &user.username,
            json!({ "reason": "wrong_password" }),
            ip.as_deref(),
        )
        .await?;
        return Ok(login_error("Thông tin đăng nhập không đúng."));
    }

    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let token = auth::create_session(
        &state.pool,
        user.id,
        &agent,
        ip.as_deref(),
        state.config.session_ttl_secs,
    )
    .await?;
    auth::audit(
        &state.pool,
        Some(user.id),
        "auth.login",
        &user.username,
        json!({}),
        ip.as_deref(),
    )
    .await?;
    sqlx::query("update users set last_login_at = now() where id = $1")
        .bind(user.id)
        .execute(&state.pool)
        .await?;

    let mut res = Redirect::to("/app").into_response();
    set_cookie(&mut res, &auth::session_cookie(&token, &state.config));
    Ok(res)
}

fn login_error(message: &str) -> Response {
    HtmlTemplate(LoginTemplate {
        error: message.to_owned(),
    })
    .into_response()
}

async fn register_page() -> impl IntoResponse {
    HtmlTemplate(RegisterTemplate {
        error: String::new(),
        username: String::new(),
        email: String::new(),
    })
}

#[derive(Deserialize)]
struct RegisterForm {
    username: String,
    email: String,
    password: String,
}

async fn register_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> Result<Response, AppError> {
    let ip = client_ip(&headers, &addr);
    if !state.rate_limiter.check(
        &ratelimit::action_key(addr.ip(), "register"),
        REGISTER_ATTEMPTS,
        ATTEMPT_WINDOW,
    ) {
        auth::audit(
            &state.pool,
            None,
            "auth.register_limited",
            "",
            json!({}),
            ip.as_deref(),
        )
        .await?;
        return Ok(status_page(
            StatusCode::TOO_MANY_REQUESTS,
            RegisterTemplate {
                error: "Quá nhiều lần thử. Hãy đợi vài phút rồi đăng ký lại.".into(),
                username: String::new(),
                email: String::new(),
            },
        ));
    }

    let username = form.username.trim().to_owned();
    let email = form.email.trim().to_owned();
    let redisplay = |msg: String| {
        HtmlTemplate(RegisterTemplate {
            error: msg,
            username: username.clone(),
            email: email.clone(),
        })
        .into_response()
    };

    if let Err(msg) = auth::valid_username(&username) {
        return Ok(redisplay(msg.to_owned()));
    }
    if let Err(msg) = auth::valid_email(&email) {
        return Ok(redisplay(msg.to_owned()));
    }
    if let Err(msg) = auth::valid_password(&form.password) {
        return Ok(redisplay(msg.to_owned()));
    }

    // Thông báo thân thiện trước; unique index trong DB vẫn là rào cản cuối cùng.
    if username_taken(&state.pool, &username).await? {
        return Ok(redisplay("Tên người dùng đã được sử dụng.".into()));
    }
    if email_taken(&state.pool, &email).await? {
        return Ok(redisplay("Email đã được sử dụng.".into()));
    }

    let hash = auth::hash_password(&form.password)?;
    // Người đăng ký đầu tiên nhận vai owner; race hiếm gặp và chấp nhận được ở bước bootstrap.
    let is_first = count_users(&state.pool).await? == 0;
    let user_id: uuid::Uuid = sqlx::query_scalar(
        "insert into users (username, email, password_hash, is_bootstrap_admin)
         values ($1, $2, $3, $4) returning id",
    )
    .bind(&username)
    .bind(&email)
    .bind(&hash)
    .bind(is_first)
    .fetch_one(&state.pool)
    .await?;
    assign_role(
        &state.pool,
        user_id,
        if is_first { "owner" } else { "member" },
    )
    .await?;
    auth::audit(
        &state.pool,
        Some(user_id),
        "auth.register",
        &username,
        json!({ "first_user": is_first }),
        ip.as_deref(),
    )
    .await?;

    // Đăng ký xong vào thẳng ứng dụng.
    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let token = auth::create_session(
        &state.pool,
        user_id,
        &agent,
        ip.as_deref(),
        state.config.session_ttl_secs,
    )
    .await?;
    let mut res = Redirect::to("/app").into_response();
    set_cookie(&mut res, &auth::session_cookie(&token, &state.config));
    Ok(res)
}

async fn logout(State(state): State<AppState>, current: CurrentUser) -> Result<Response, AppError> {
    auth::revoke_session(&state.pool, current.user.session_id).await?;
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.logout",
        &current.user.username,
        json!({}),
        None,
    )
    .await?;
    let mut res = Redirect::to("/login").into_response();
    set_cookie(&mut res, &auth::clear_session_cookie(&state.config));
    Ok(res)
}

async fn logout_all(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let revoked = auth::revoke_all_sessions(&state.pool, current.user.id, None).await?;
    auth::audit(
        &state.pool,
        Some(current.user.id),
        "auth.logout_all",
        &current.user.username,
        json!({ "revoked": revoked }),
        None,
    )
    .await?;
    let mut res = Redirect::to("/login").into_response();
    set_cookie(&mut res, &auth::clear_session_cookie(&state.config));
    Ok(res)
}

async fn dashboard(current: CurrentUser) -> Result<impl IntoResponse, AppError> {
    Ok(HtmlTemplate(DashboardTemplate {
        user: user_view(&current.user),
    }))
}

async fn account(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<impl IntoResponse, AppError> {
    // host(ip) trả về text để không cần feature ipnet; id đổi tên là ip_output tránh đè cột ip.
    let rows = sqlx::query_as::<_, SessionListRow>(
        "select id, host(ip) as ip_host, user_agent, created_at, expires_at
         from sessions
         where user_id = $1 and revoked_at is null and expires_at > now()
         order by created_at desc",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;

    let sessions = rows
        .into_iter()
        .map(|r| SessionView {
            current: r.id == current.user.session_id,
            ip: r.ip_host.unwrap_or_default(),
            agent: truncate(&r.user_agent, 60),
            created: fmt_time(r.created_at),
            expires: fmt_time(r.expires_at),
        })
        .collect();

    Ok(HtmlTemplate(AccountTemplate {
        user: user_view(&current.user),
        sessions,
    }))
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate))
}

// ---------- trợ giúp ----------

/// IP thật của client: ưu tiên X-Forwarded-For khi đứng sau reverse proxy.
/// Proxy phải được cấu hình dọn header này — chốt lại ở G11.
fn client_ip(headers: &HeaderMap, addr: &SocketAddr) -> Option<String> {
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = xff.split(',').next() {
            let candidate = first.trim();
            if !candidate.is_empty() {
                return Some(candidate.to_owned());
            }
        }
    }
    Some(addr.ip().to_string())
}

fn set_cookie(res: &mut Response, value: &str) {
    if let Ok(header) = HeaderValue::from_str(value) {
        res.headers_mut().append(SET_COOKIE, header);
    }
}

fn status_page<T: askama::Template>(status: StatusCode, template: T) -> Response {
    let mut res = HtmlTemplate(template).into_response();
    *res.status_mut() = status;
    res
}

fn user_view(u: &auth::SessionUserRow) -> UserView {
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        is_admin: u.is_bootstrap_admin,
    }
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn fmt_time(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%H:%M %d/%m/%Y UTC").to_string()
}

#[derive(sqlx::FromRow)]
struct SessionListRow {
    id: uuid::Uuid,
    ip_host: Option<String>,
    user_agent: String,
    created_at: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
}

async fn count_users(pool: &sqlx::PgPool) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users")
        .fetch_one(pool)
        .await?;
    Ok(n)
}

async fn username_taken(pool: &sqlx::PgPool, username: &str) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users where username = $1")
        .bind(username)
        .fetch_one(pool)
        .await?;
    Ok(n > 0)
}

async fn email_taken(pool: &sqlx::PgPool, email: &str) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar("select count(*) from users where email = $1")
        .bind(email)
        .fetch_one(pool)
        .await?;
    Ok(n > 0)
}

async fn assign_role(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
    role_key: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into user_roles (user_id, role_id) select $1, r.id from roles r where r.key = $2",
    )
    .bind(user_id)
    .bind(role_key)
    .execute(pool)
    .await?;
    Ok(())
}
