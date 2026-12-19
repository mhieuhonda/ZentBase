//! G16 — trang web dashboard: trang chính, widget render SVG phía server,
//! realtime qua SSE của hub G7, xuất PNG/PDF và báo cáo định kỳ.
//!
//! Bố cục mỗi người một kiểu như prefs dạng xem của G4 (`dash_prefs`);
//! sắp bằng kéo thả (dashboard.js gửi vị trí khi thả). Widget dùng đúng bộ
//! lọc của dạng xem G4; bảng lớn đọc kết quả tính sẵn của worker.

use askama::Template;
use axum::extract::{Form, Path, Query, RawForm, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use uuid::Uuid;

// G12: filter dịch `|tr` cho template — alias module i18n cho khớp.
use crate::i18n as filters;
use crate::ratelimit;
use crate::routes::real_ip;

use crate::auth::audit;
use crate::authz::{self, CurrentUser};
use crate::dashboards::{self, Point, WidgetData};
use crate::data;
use anyhow::anyhow;
use sqlx::AssertSqlSafe;

use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, NotFoundTemplate, UserView};

/// Trần số bản ghi đọc cho một widget client-side (bảng E2EE). Vượt trần thì
/// phản hồi mang `truncated: true` để trình duyệt nói rõ số liệu chỉ tính trên
/// một phần thay vì âm thầm.
const E2EE_WIDGET_MAX: usize = 100_000;

fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u.role_name.clone().unwrap_or_else(|| "Thành viên".into()),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".into()),
        can_manage_members: current.can(authz::MEMBER_MANAGE),
        can_read_audit: current.can(authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: u.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

// ---------- quyền ----------

/// Quyền sửa cấu trúc dashboard (tạo dashboard, thêm / sửa widget, thêm báo cáo):
/// cần `record.edit` như mọi đường ghi dữ liệu khác.
fn can_edit(current: &CurrentUser) -> bool {
    current.can(authz::RECORD_EDIT)
}

/// Cánh cửa base cho mọi handler dashboard (audit 1.1a): dashboard gắn base
/// riêng tư — người ngoài base 404 như không tồn tại, kể cả khi giữ id.
async fn dash_base_gate(
    state: &AppState,
    current: &CurrentUser,
    base_id: Uuid,
) -> Result<bool, AppError> {
    Ok(authz::can_access_base(&state.pool, current, base_id).await?)
}

/// Được xoá / đổi một thứ do `created_by` dựng: chính người tạo hoặc `base.admin`
/// (`created_by` rỗng — người tạo đã bị xoá — thì chỉ base.admin).
fn owns_dash(current: &CurrentUser, created_by: Option<Uuid>) -> bool {
    match created_by {
        Some(id) => id == current.user.id || current.can(authz::BASE_ADMIN),
        None => current.can(authz::BASE_ADMIN),
    }
}

/// Email nhận báo cáo hợp lệ: có phần tên máy, không ký tự điều khiển / khoảng
/// trắng, tối đa 254 ký tự — chặn CRLF chui vào lời nhắn SMTP (xem dash_worker).
fn valid_recipient(s: &str) -> bool {
    s.len() <= 254
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && match s.split_once('@') {
            Some((local, domain)) => {
                !local.is_empty() && !domain.is_empty() && !domain.contains('@')
            }
            None => false,
        }
}

/// Ghi audit rồi trả trang 403 cho các handler dashboard thiếu quyền.
async fn deny_dash(
    state: &AppState,
    current: &CurrentUser,
    path: &str,
    required: &str,
) -> Response {
    let _ = audit(
        &state.pool,
        Some(current.user.id),
        "access.denied",
        path,
        serde_json::json!({ "required": required, "reason": "dashboard_not_allowed" }),
        None,
    )
    .await;
    authz::forbidden_page()
}

// ---------- context cho template ----------

/// Một widget đã render cho template: SVG / số / bảng, kèm metadata.
pub struct WidgetView {
    pub id: Uuid,
    pub dashboard_id: Uuid,
    #[allow(dead_code)] // giữ nguồn dữ liệu widget; data-space dùng space_attr
    pub base_id: Uuid,
    pub kind: String,
    pub title: String,
    pub svg: String,
    pub stat: f64,
    pub stat_display: String,
    #[allow(dead_code)] // hiển thị qua stat/stat_display; cờ dùng ở fragment khác
    pub has_stat: bool,
    pub rows: Vec<(String, String)>,
    pub is_table: bool,
    pub computed_at: String,
    pub precomputed: bool,
    pub rows_scanned: i64,
    pub e2ee: bool,
    /// Thuộc tính data-space cho client E2EE: id không gian e2ee_spaces của
    /// base nếu có, không thì base_id — client loadDek cần đúng id không gian
    /// (audit V2-2), template đọc trường tính sẵn này thay vì unwrap_or.
    pub space_attr: Uuid,
    #[allow(dead_code)] // hiển thị qua rows/svg; giữ để đối chiếu nguồn widget
    pub table_id: Option<Uuid>,
    pub span: i32,
    /// Điểm thô cho JS (E2EE) và cho xuất ảnh.
    pub points: Vec<Point>,
    /// Cấu hình gốc dạng JSON — gửi lại trình soạn thảo / client E2EE.
    #[allow(dead_code)] // giữ để gửi lại client khi cần
    pub config_json: String,
}

pub struct ReportView {
    pub id: Uuid,
    pub recipients: String,
    pub schedule: String,
    pub hour: i32,
    pub is_active: bool,
    pub last_sent_at: String,
    pub last_error: String,
    /// Người xem được bật/tắt/xoá báo cáo này: người tạo hoặc base.admin.
    pub can_manage: bool,
}

#[derive(Template)]
#[template(path = "dashboard_list.html")]
pub struct DashboardsTemplate {
    pub user: UserView,
    pub base_id: Uuid,
    pub base_name: String,
    pub dashboards: Vec<(Uuid, String)>,
    /// Có quyền tạo dashboard (record.edit) — ẩn form tạo khi không có.
    pub can_edit: bool,
    pub err: String,
}

#[derive(Template)]
#[template(path = "dashboard_detail.html")]
pub struct DashboardDetailTemplate {
    pub user: UserView,
    pub dashboard_id: Uuid,
    pub base_id: Uuid,
    pub base_name: String,
    pub dash_name: String,
    pub widgets: Vec<WidgetView>,
    pub reports: Vec<ReportView>,
    pub tables: Vec<(Uuid, String)>,
    pub views: Vec<(Uuid, String)>,
    pub base_fields: Vec<(String, String)>,
    pub hours: Vec<i32>,
    /// Có quyền sửa widget / thêm báo cáo (record.edit).
    pub can_edit: bool,
    /// Được xoá dashboard: người tạo hoặc base.admin.
    pub can_delete: bool,
    /// Danh sách bảng có widget, dạng JSON — client mở một SSE mỗi bảng.
    pub tables_json: String,
    pub err: String,
    pub ok: String,
}

/// Fragment một widget — HTMX lấy lại khi realtime đụng bảng của widget.
#[derive(Template)]
#[template(path = "widget_frag.html")]
pub struct WidgetFragTemplate {
    pub user: UserView,
    /// Hiện nút xoá widget khi người xem có record.edit.
    pub can_edit: bool,
    pub widgets: Vec<WidgetView>,
}

// ---------- query / form ----------

#[derive(Deserialize)]
pub struct DashQuery {
    pub err: Option<String>,
    pub ok: Option<String>,
}

#[derive(Deserialize)]
pub struct WidgetForm {
    pub kind: String,
    pub title: Option<String>,
    pub table_id: Option<Uuid>,
    pub view_id: Option<Uuid>,
    pub field: Option<String>,
    pub group: Option<String>,
    pub date_field: Option<String>,
    pub granularity: Option<String>,
    pub func: Option<String>,
    pub top: Option<i64>,
    pub span: Option<i32>,
    pub filters_json: Option<String>,
    pub id: Option<Uuid>,
}

#[derive(Deserialize)]
pub struct ReportForm {
    pub recipients: String,
    pub schedule: String,
    pub hour: Option<i32>,
}

#[derive(Deserialize)]
pub struct LayoutForm {
    pub layout: String,
}

fn parse_multi_form(raw: &axum::body::Bytes) -> std::collections::HashMap<String, Vec<String>> {
    form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .fold(std::collections::HashMap::new(), |mut acc, (k, v)| {
            acc.entry(k).or_default().push(v);
            acc
        })
}

// ---------- trang ----------

/// GET trên các endpoint hành động (widgets/layout/reports) mở lại trang
/// dashboard chứa chúng thay vì chết 405 khi dán URL trực tiếp.
pub async fn dashboard_redirect(Path(dashboard_id): Path<Uuid>) -> Response {
    Redirect::to(&format!("/app/dashboards/{dashboard_id}")).into_response()
}

pub async fn dashboard_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
    Query(q): Query<DashQuery>,
) -> Result<Response, AppError> {
    if !dash_base_gate(&state, &current, base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let dashes = dashboards::list_dashboards(&state.pool, base_id).await?;
    let base_name: String = sqlx::query_scalar("select name from bases where id = $1")
        .bind(base_id)
        .fetch_optional(&state.pool)
        .await?
        .unwrap_or_default();
    Ok(HtmlTemplate(DashboardsTemplate {
        user: user_view(&current),
        base_id,
        base_name,
        dashboards: dashes.into_iter().map(|d| (d.id, d.name)).collect(),
        can_edit: can_edit(&current),
        err: q.err.unwrap_or_default(),
    })
    .into_response())
}

pub async fn dashboard_detail(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(dashboard_id): Path<Uuid>,
    Query(q): Query<DashQuery>,
) -> Result<Response, AppError> {
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if !dash_base_gate(&state, &current, dash.base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let widgets = dashboards::list_widgets(&state.pool, dashboard_id).await?;
    let mut views = Vec::new();
    for w in &widgets {
        views.push(render_widget_view(&state, dash.base_id, w).await?);
    }
    let reports = dashboards::list_reports(&state.pool, dashboard_id).await?;
    let tables: Vec<(Uuid, String)> =
        sqlx::query_as("select id, name from db_tables where base_id = $1 order by position")
            .bind(dash.base_id)
            .fetch_all(&state.pool)
            .await?;
    let dviews: Vec<(Uuid, String)> = sqlx::query_as(
        "select v.id, v.name from db_views v join db_tables t on t.id = v.table_id
         where t.base_id = $1 order by v.name",
    )
    .bind(dash.base_id)
    .fetch_all(&state.pool)
    .await?;
    let fields: Vec<(String, String)> = sqlx::query_as(
        "select f.key, f.name from fields f join db_tables t on t.id = f.table_id
         where t.base_id = $1 order by t.position, f.position",
    )
    .bind(dash.base_id)
    .fetch_all(&state.pool)
    .await?;
    let mut widget_tables: Vec<Uuid> = widgets
        .iter()
        .filter_map(|w| dashboards::WidgetConfig::parse(&w.config).table_id)
        .collect();
    widget_tables.sort();
    widget_tables.dedup();
    Ok(HtmlTemplate(DashboardDetailTemplate {
        user: user_view(&current),
        dashboard_id,
        base_id: dash.base_id,
        base_name: sqlx::query_scalar("select name from bases where id = $1")
            .bind(dash.base_id)
            .fetch_one(&state.pool)
            .await?,
        dash_name: dash.name,
        widgets: views,
        reports: reports
            .into_iter()
            .map(|r| ReportView {
                id: r.id,
                recipients: r.recipients,
                schedule: r.schedule,
                hour: r.hour,
                is_active: r.is_active,
                last_sent_at: r
                    .last_sent_at
                    .map(|t| t.format("%d/%m/%Y %H:%M UTC").to_string())
                    .unwrap_or_else(|| "—".into()),
                last_error: r.last_error,
                can_manage: can_edit(&current) && owns_dash(&current, Some(r.created_by)),
            })
            .collect(),
        tables,
        views: dviews,
        base_fields: fields,
        hours: (0..24).collect(),
        can_edit: can_edit(&current),
        can_delete: can_edit(&current) && owns_dash(&current, dash.created_by),
        tables_json: serde_json::to_string(&widget_tables).unwrap_or_else(|_| "[]".into()),
        err: q.err.unwrap_or_default(),
        ok: q.ok.unwrap_or_default(),
    })
    .into_response())
}

/// Tổng hợp + render một widget. Bảng lớn đọc kết quả tính sẵn; bảng của
/// base E2EE không tổng hợp ở server — client mở khoá rồi tự tính.
async fn render_widget_view(
    state: &AppState,
    base_id: Uuid,
    w: &dashboards::WidgetRow,
) -> Result<WidgetView, AppError> {
    let wc = dashboards::WidgetConfig::parse(&w.config);
    let e2ee_space = crate::e2ee::space_of(&state.pool, "base", base_id).await?;
    let is_e2ee = e2ee_space.is_some();
    let space_attr = e2ee_space.map(|sp| sp.id).unwrap_or(base_id);

    let mut wd = WidgetData::default();
    let mut e2ee = false;
    if let Some(tid) = wc.table_id {
        let live = live_count_of(state, tid).await?;
        // Base riêng tư: server không tổng hợp, kể cả khi bảng lớn đã có kết quả tính sẵn.
        if is_e2ee {
            e2ee = true;
        } else if live >= dashboards::LARGE_TABLE {
            wd = dashboards::load_aggregates(&state.pool, w.id)
                .await?
                .unwrap_or_default();
        } else {
            // Một widget cấu hình sai không được làm sập cả trang dashboard.
            wd = match dashboards::compute_widget(&state.pool, w).await {
                Ok(wd) => wd,
                Err(e) => {
                    tracing::warn!(%e, "widget {} tính lỗi", w.id);
                    Default::default()
                }
            };
        }
    }
    if is_e2ee {
        e2ee = true;
    }

    let title = if wc.title.is_empty() {
        w.kind.clone()
    } else {
        wc.title.clone()
    };
    let svg = match w.kind.as_str() {
        "bar" => dashboards::render_bar(&wd, &title),
        "hbar" => dashboards::render_hbar(&wd, &title),
        "time" => dashboards::render_time(&wd, &title),
        "pie" => dashboards::render_pie(&wd, &title),
        _ => String::new(),
    };
    let rows: Vec<(String, String)> = wd
        .rows
        .iter()
        .map(|p| (p.label.clone(), dashboards::fmt_num(p.value)))
        .collect();
    Ok(WidgetView {
        id: w.id,
        dashboard_id: w.dashboard_id,
        base_id,
        kind: w.kind.clone(),
        title,
        svg,
        stat: wd.stat,
        stat_display: dashboards::fmt_num(wd.stat),
        has_stat: w.kind == "stat",
        rows,
        is_table: w.kind == "table",
        computed_at: wd.computed_at.format("%H:%M:%S %d/%m UTC").to_string(),
        precomputed: wd.precomputed,
        rows_scanned: wd.rows_scanned,
        e2ee,
        space_attr,
        table_id: wc.table_id,
        span: w.span.clamp(1, 2),
        points: if w.kind == "table" {
            vec![]
        } else {
            wd.points.clone()
        },
        config_json: w.config.to_string(),
    })
}

/// Số dòng sống của bảng, qua cache `dash_table_stats` (10 phút).
async fn live_count_of(state: &AppState, table_id: Uuid) -> Result<i64, AppError> {
    if let Some(n) = dashboards::cached_live_count(&state.pool, table_id).await? {
        return Ok(n);
    }
    let physical: Option<String> =
        sqlx::query_scalar("select physical_name from db_tables where id = $1")
            .bind(table_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some(physical) = physical else {
        return Ok(0);
    };
    let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "select count(*) from {physical} where deleted_at is null"
    )))
    .fetch_one(&state.pool)
    .await?;
    sqlx::query(
        "insert into dash_table_stats (table_id, live_count, changed_at, checked_at)
         values ($1, $2, now(), now())
         on conflict (table_id) do update
         set live_count = $2, checked_at = now()",
    )
    .bind(table_id)
    .bind(n)
    .execute(&state.pool)
    .await?;
    Ok(n)
}

// ---------- realtime ----------

/// SSE của dashboard theo bảng: room key = table_id nên nhiều dashboard
/// cùng bảng dùng chung fan-out `publish_record` của hub G7 — không kênh
/// riêng song song nào được dựng ở đây.
pub async fn dashboard_events(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, table_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    // Dashboard của base private: người ngoài base không nhận realtime.
    if !dash_base_gate(&state, &current, dash.base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    // Chỉ nhận sự kiện của bảng mà một widget của chính dashboard này dùng.
    let used: bool = sqlx::query_scalar(
        "select exists (select 1 from dash_widgets w
         where w.dashboard_id = $1 and w.config->>'table_id' = $2::text)",
    )
    .bind(dashboard_id)
    .bind(table_id.to_string())
    .fetch_one(&state.pool)
    .await?;
    if !used {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some((_conn, rx)) = state.hub.join(
        table_id,
        table_id,
        current.user.id,
        &current.user.username,
        &current.user.display_name,
    ) else {
        // Phòng đạt trần 64 peer: trả 429 như ba handler SSE khác thay vì
        // expect panic giết connection (audit 2.1).
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            "phòng đang quá đông, thử lại sau",
        )
            .into_response());
    };
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let sse = Event::default().event(ev.name).data(ev.data);
            (Ok::<_, std::convert::Infallible>(sse), rx)
        })
    });
    let mut res = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(5))
                .text("ping"),
        )
        .into_response();
    // SSE mang presence theo phiên — không cho middleware/proxy cache,
    // giống mọi handler SSE khác của hệ thống.
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

pub async fn widget_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, widget_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    let Some(w) = dashboards::load_widget(&state.pool, widget_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if w.dashboard_id != dashboard_id {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    let v = render_widget_view(&state, dash.base_id, &w).await?;
    Ok(HtmlTemplate(WidgetFragTemplate {
        user: user_view(&current),
        can_edit: can_edit(&current),
        widgets: vec![v],
    })
    .into_response())
}

// ---------- CRUD dashboard / widget / layout ----------

pub async fn create_dashboard_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/bases/{base_id}/dashboards"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    // Tạo dashboard trong base của người khác = mạo danh dữ liệu base đó.
    if !dash_base_gate(&state, &current, base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let form = parse_multi_form(&raw);
    let name = form
        .get("name")
        .and_then(|v| v.first().cloned())
        .unwrap_or_default();
    let name = name.trim();
    if name.is_empty() || name.len() > 120 {
        return Ok(
            Redirect::to(&format!("/app/bases/{base_id}/dashboards?err=invalid_name"))
                .into_response(),
        );
    }
    let id = dashboards::create_dashboard(&state.pool, base_id, name, current.user.id).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.created",
        name,
        serde_json::json!({ "dashboard_id": id, "base_id": base_id }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/dashboards/{id}")).into_response())
}

pub async fn delete_dashboard_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(dashboard_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if !dash_base_gate(&state, &current, dash.base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    // Xoá dashboard là việc của người tạo nó hoặc quản trị (base.admin).
    if !can_edit(&current) || !owns_dash(&current, dash.created_by) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/delete"),
            authz::BASE_ADMIN,
        )
        .await);
    }
    dashboards::delete_dashboard(&state.pool, dashboard_id).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.deleted",
        &dash.name,
        serde_json::json!({ "dashboard_id": dashboard_id }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/bases/{}/dashboards", dash.base_id)).into_response())
}

pub async fn widget_save_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(dashboard_id): Path<Uuid>,
    Form(form): Form<WidgetForm>,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/widgets"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    if !["stat", "bar", "hbar", "time", "pie", "table"].contains(&form.kind.as_str()) {
        return Ok(
            Redirect::to(&format!("/app/dashboards/{dashboard_id}?err=bad_kind")).into_response(),
        );
    }
    let title = form.title.unwrap_or_default().trim().to_string();
    if title.len() > 120 {
        return Ok(
            Redirect::to(&format!("/app/dashboards/{dashboard_id}?err=bad_title")).into_response(),
        );
    }
    if form.table_id.is_none() {
        return Ok(
            Redirect::to(&format!("/app/dashboards/{dashboard_id}?err=widget")).into_response(),
        );
    }
    let table_id = form.table_id.unwrap_or_default();
    // Bộ lọc của widget đi qua đúng validator của G4: JSON hỏng hoặc op /
    // trường lạ đều bị đẩy về với err=widget thay vì thành SQL lỗi về sau.
    let widget_err =
        || Redirect::to(&format!("/app/dashboards/{dashboard_id}?err=widget")).into_response();
    let filters: Vec<data::FilterCond> = match form.filters_json.as_deref() {
        None | Some("") => vec![],
        Some(s) => match serde_json::from_str(s) {
            Ok(v) => v,
            Err(_) => return Ok(widget_err()),
        },
    };
    match state.meta.schema(&state.pool, table_id).await? {
        Some(schema) => {
            if filters
                .iter()
                .any(|f| crate::views::validate_filter_cond(&schema, f).is_err())
            {
                return Ok(widget_err());
            }
        }
        None => return Ok(widget_err()),
    }
    let cfg = serde_json::json!({
        "table_id": form.table_id,
        "view_id": form.view_id,
        "title": title,
        "func": form.func.unwrap_or_else(|| "count".into()),
        "field": form.field.unwrap_or_default(),
        "group": form.group.unwrap_or_default(),
        "date_field": form.date_field.unwrap_or_default(),
        "granularity": form.granularity.unwrap_or_else(|| "day".into()),
        "top": form.top.unwrap_or(10).clamp(dashboards::TOP_N_RANGE.0, dashboards::TOP_N_RANGE.1),
        "filters": filters,
    });
    // Lưới dashboard 2 cột: span ngoài 1..2 làm layout sinh cột ảo, xếp chồng loạn.
    let span = form.span.unwrap_or(2).clamp(1, 2);
    let id =
        dashboards::save_widget(&state.pool, dashboard_id, form.id, &form.kind, &cfg, span).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        if form.id.is_some() {
            "dashboard.widget_saved"
        } else {
            "dashboard.widget_added"
        },
        &title,
        serde_json::json!({ "dashboard_id": dashboard_id, "widget_id": id, "kind": form.kind }),
        None,
    )
    .await?;
    // Widget mới trên bảng lớn: tính sẵn ngay để lần mở đầu không trống.
    let w = dashboards::load_widget(&state.pool, id)
        .await?
        .ok_or_else(|| AppError(anyhow!("widget vừa lưu biến mất")))?;
    let wc = dashboards::WidgetConfig::parse(&w.config);
    if let Some(tid) = wc.table_id {
        let live = live_count_of(&state, tid).await?;
        if live >= dashboards::LARGE_TABLE {
            if let Ok(wd) = dashboards::compute_widget(&state.pool, &w).await {
                let _ = dashboards::store_aggregates(&state.pool, id, &wd).await;
            }
        }
    }
    Ok(Redirect::to(&format!("/app/dashboards/{dashboard_id}")).into_response())
}

pub async fn widget_delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, widget_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/widgets/{widget_id}/delete"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    dashboards::delete_widget(&state.pool, widget_id, dashboard_id).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.widget_removed",
        "",
        serde_json::json!({ "dashboard_id": dashboard_id, "widget_id": widget_id }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/dashboards/{dashboard_id}")).into_response())
}

/// Lưu bố cục kéo thả: [{id, x, y, w, h}] riêng cho người dùng hiện tại.
pub async fn layout_save_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(dashboard_id): Path<Uuid>,
    Form(form): Form<LayoutForm>,
) -> Result<Response, AppError> {
    let layout: Vec<dashboards::LayoutItem> =
        serde_json::from_str(&form.layout).unwrap_or_default();
    let mut layout = layout;
    layout.truncate(200);
    match dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        Some(dash) => {
            if !dash_base_gate(&state, &current, dash.base_id).await? {
                return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
            }
        }
        None => {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    }
    dashboards::set_dash_prefs(
        &state.pool,
        current.user.id,
        dashboard_id,
        &dashboards::DashPrefs { layout },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------- xuất PNG / PDF ----------

pub async fn export_dashboard(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, format)): Path<(Uuid, String)>,
) -> Result<Response, AppError> {
    if format != "png" && format != "pdf" {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    // Xuất PNG/PDF là đọc dữ liệu widget của dashboard: cùng cánh cửa base.
    if !dash_base_gate(&state, &current, dash.base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let widgets = dashboards::list_widgets(&state.pool, dashboard_id).await?;
    let mut charts = Vec::new();
    for w in &widgets {
        let v = render_widget_view(&state, dash.base_id, w).await?;
        charts.push(crate::dashboards_export::ChartSpec {
            kind: v.kind.clone(),
            title: v.title.clone(),
            stat: v.stat,
            points: v.points.clone(),
            rows: v.rows.clone(),
        });
    }
    let bytes = if format == "png" {
        crate::dashboards_export::compose_png(&dash.name, &charts)
    } else {
        crate::dashboards_export::compose_pdf(&dash.name, &charts)
    };
    let checksum = crate::files::hex_digest(&bytes);
    dashboards::insert_snapshot(
        &state.pool,
        dashboard_id,
        &format,
        &checksum,
        bytes.len() as i64,
        Some(current.user.id),
    )
    .await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.exported",
        &dash.name,
        serde_json::json!({ "dashboard_id": dashboard_id, "format": format }),
        None,
    )
    .await?;
    let fname = format!("zentbase-dashboard-{dashboard_id}.{format}");
    let ctype = if format == "png" {
        "image/png"
    } else {
        "application/pdf"
    };
    let cd = format!("attachment; filename=\"{fname}\"");
    let resp = Response::builder()
        .header(header::CONTENT_TYPE, ctype)
        .header(header::CONTENT_DISPOSITION, cd)
        .body(axum::body::Body::from(bytes))
        .map_err(|e| AppError(anyhow!(e)))?;
    Ok(resp.into_response())
}

// ---------- báo cáo định kỳ ----------

pub async fn report_create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(dashboard_id): Path<Uuid>,
    Form(form): Form<ReportForm>,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/reports"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let recipients: Vec<String> = form
        .recipients
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| valid_recipient(s))
        .collect();
    if recipients.is_empty() || recipients.len() > 20 {
        return Ok(Redirect::to(&format!(
            "/app/dashboards/{dashboard_id}?err=bad_recipients"
        ))
        .into_response());
    }
    if !["daily", "weekly", "monthly"].contains(&form.schedule.as_str()) {
        return Ok(
            Redirect::to(&format!("/app/dashboards/{dashboard_id}?err=bad_schedule"))
                .into_response(),
        );
    }
    let hour = form.hour.unwrap_or(8).clamp(0, 23);
    dashboards::create_report(
        &state.pool,
        dashboard_id,
        current.user.id,
        &recipients.join(", "),
        &form.schedule,
        hour,
    )
    .await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.report_created",
        &recipients.join(", "),
        serde_json::json!({ "dashboard_id": dashboard_id, "schedule": form.schedule, "hour": hour }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/dashboards/{dashboard_id}?ok=report_added")).into_response())
}

pub async fn report_delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, report_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/reports/{report_id}/delete"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some(report) = dashboards::report_of(&state.pool, dashboard_id, report_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if !owns_dash(&current, Some(report.created_by)) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/reports/{report_id}/delete"),
            authz::BASE_ADMIN,
        )
        .await);
    }
    dashboards::delete_report(&state.pool, report_id).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "dashboard.report_removed",
        "",
        serde_json::json!({ "dashboard_id": dashboard_id, "report_id": report_id }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/dashboards/{dashboard_id}")).into_response())
}

pub async fn report_toggle_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((dashboard_id, report_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !can_edit(&current) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/reports/{report_id}/toggle"),
            authz::RECORD_EDIT,
        )
        .await);
    }
    if let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? {
        if !dash_base_gate(&state, &current, dash.base_id).await? {
            return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
        }
    } else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some(report) = dashboards::report_of(&state.pool, dashboard_id, report_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if !owns_dash(&current, Some(report.created_by)) {
        return Ok(deny_dash(
            &state,
            &current,
            &format!("/app/dashboards/{dashboard_id}/reports/{report_id}/toggle"),
            authz::BASE_ADMIN,
        )
        .await);
    }
    dashboards::toggle_report(&state.pool, report_id).await?;
    Ok(Redirect::to(&format!("/app/dashboards/{dashboard_id}")).into_response())
}

// ---------- dữ liệu widget (JSON) ----------

/// GET /app/dashboards/{dash}/widgets/{id}/data
/// Bảng thường: số liệu tổng hợp sẵn. Bảng E2EE: trả về đúng các giá trị
/// cần thiết để client tự tính — server không tổng hợp gì trên base riêng tư.
pub async fn widget_data_json(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
    Path((dashboard_id, widget_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    // 3.10: E2EE đọc tới 100.000 bản ghi mỗi GET (200 truy vấn DB/vòng)
    // mà endpoint không có gate tần suất — 30 lần/phút theo IP là trần hợp lý.
    if !state.rate_limiter.check(
        &ratelimit::action_key(real_ip(&headers, &addr), "widget_data_json"),
        30,
        std::time::Duration::from_secs(60),
    ) {
        return Ok((StatusCode::TOO_MANY_REQUESTS, "quá nhiều lần tải widget").into_response());
    }
    let Some(w) = dashboards::load_widget(&state.pool, widget_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if w.dashboard_id != dashboard_id {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some(dash) = dashboards::load_dashboard(&state.pool, dashboard_id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    // Trả giá trị bản ghi của base private (kể cả ciphertext E2EE) cho người
    // ngoài base = rò dữ liệu; widget JSON cũng phải qua cánh cửa base.
    if !dash_base_gate(&state, &current, dash.base_id).await? {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let e2ee_space = crate::e2ee::space_of(&state.pool, "base", dash.base_id).await?;
    let is_e2ee = e2ee_space.is_some();
    if !is_e2ee {
        let wd = dashboards::compute_widget(&state.pool, &w).await?;
        return Ok(axum::Json(serde_json::json!({
            "e2ee": false,
            "computed_at": wd.computed_at.to_rfc3339(),
            "stat": wd.stat,
            "points": wd.points,
            "rows": wd.rows,
            "precomputed": wd.precomputed,
        }))
        .into_response());
    }
    // E2EE: gửi giá trị thô của đúng các trường widget dùng — client tổng hợp.
    let wc = dashboards::WidgetConfig::parse(&w.config);
    let Some(tid) = wc.table_id else {
        return Ok(axum::Json(serde_json::json!({ "e2ee": true, "records": [] })).into_response());
    };
    let schema = state
        .meta
        .schema(&state.pool, tid)
        .await?
        .ok_or_else(|| AppError(anyhow!("bảng của widget không tồn tại")))?;
    // Đọc hết bảng theo con trỏ (mỗi khối 500) — widget client-side tính trên
    // toàn bộ bản ghi; vượt trần thì báo `truncated` để client nói rõ thay vì
    // âm thầm chỉ tính một phần.
    let mut records: Vec<data::RecordOut> = vec![];
    let mut cursor: Option<(Vec<serde_json::Value>, Uuid)> = None;
    let mut truncated = false;
    loop {
        let params = data::ListParams {
            limit: 500,
            cursor: cursor.clone(),
            ..Default::default()
        };
        let (page, next) = data::list_records(&state.pool, &schema, &params).await?;
        records.extend(page);
        match next {
            Some(c) => {
                if records.len() >= E2EE_WIDGET_MAX {
                    truncated = true;
                    break;
                }
                cursor = Some(c);
            }
            None => break,
        }
    }
    let rows: Vec<serde_json::Value> = records
        .iter()
        .map(|r| {
            let mut o = serde_json::Map::new();
            if !wc.field.is_empty() {
                o.insert(
                    "f".into(),
                    r.data
                        .get(&wc.field)
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                );
            }
            if !wc.group.is_empty() {
                o.insert(
                    "g".into(),
                    r.data
                        .get(&wc.group)
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                );
            }
            if !wc.date_field.is_empty() {
                o.insert(
                    "d".into(),
                    r.data
                        .get(&wc.date_field)
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                );
            }
            serde_json::Value::Object(o)
        })
        .collect();
    Ok(axum::Json(serde_json::json!({
        "e2ee": true,
        // Client loadDek cần đúng e2ee_spaces.id — không phải base_id (V2-2).
        "space_id": e2ee_space.map(|sp| sp.id),
        "kind": w.kind,
        "func": wc.func,
        "records": rows,
        "truncated": truncated,
    }))
    .into_response())
}
