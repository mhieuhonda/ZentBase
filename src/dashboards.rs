//! G16 — dashboard & báo cáo: widget tổng hợp trên dữ liệu base.
//!
//! Nguyên tắc:
//! - Widget dùng đúng bộ lọc của dạng xem (G4) qua `data::filter_where`;
//!   đè thêm được bộ lọc riêng — không cú pháp lọc mới nào được phát minh.
//! - Số liệu tính bằng SQL tổng hợp trên cột vật lý của bảng rec_*; giá trị
//!   người dùng đi qua bind, tên bảng / cột là nội bộ (AssertSqlSafe).
//! - Bảng lớn (>= LARGE_TABLE) không quét lúc mở trang: worker tính trước vào
//!   `dash_aggregates`; widget chỉ đọc kết quả sẵn kèm mốc `computed_at`.
//! - Chart vẽ SVG phía server, không thư viện ngoài.
//!
//! E2EE: widget trên base đã bật E2EE không tổng hợp ở server — web layer
//! trả dấu `e2ee` cho client mở khoá rồi tự tính (dashboard.js).

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool, Row};
use uuid::Uuid;

use crate::data::{self, FilterCond, TableSchema};
use crate::error::AppError;
use crate::views::{self, ViewConfig};

/// Ngưỡng bảng "lớn": từ mức này widget buộc đọc kết quả tính sẵn (tiêu chí
/// 100 nghìn dòng mở dưới 2 giây).
pub const LARGE_TABLE: i64 = 50_000;

/// Số bucket tối đa một chart hiển thị.
const MAX_BUCKETS: i64 = 60;

/// Khoảng top-N cho widget bảng (5–20).
pub const TOP_N_RANGE: (i64, i64) = (5, 20);

// ---------- model ----------

#[derive(sqlx::FromRow)]
// created_by / created_at / updated_at chưa đọc ở UI — giữ khớp cột bảng.
#[allow(dead_code)]
pub struct DashboardRow {
    pub id: Uuid,
    pub base_id: Uuid,
    pub name: String,
    #[sqlx(default)]
    pub created_by: Option<Uuid>,
    #[sqlx(default)]
    pub created_at: DateTime<Utc>,
    #[sqlx(default)]
    pub updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
// position chưa đọc ở UI — giữ khớp cột bảng.
#[allow(dead_code)]
pub struct WidgetRow {
    pub id: Uuid,
    pub dashboard_id: Uuid,
    pub kind: String,
    pub config: Value,
    #[sqlx(default)]
    pub position: i32,
    #[sqlx(default)]
    pub span: i32,
}

/// Cấu hình widget trong `config` JSONB — cùng hình thức với ViewConfig.
#[derive(Default, Deserialize)]
// last_days chưa đọc trực tiếp — parse qua serde các đường khác.
#[allow(dead_code)]
pub struct WidgetConfig {
    #[serde(default)]
    pub table_id: Option<Uuid>,
    #[serde(default)]
    pub view_id: Option<Uuid>,
    #[serde(default)]
    pub filters: Vec<FilterCond>,
    #[serde(default)]
    pub func: String,
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub date_field: String,
    #[serde(default)]
    pub granularity: String,
    #[serde(default)]
    pub last_days: i64,
    #[serde(default)]
    pub top: i64,
    #[serde(default)]
    pub title: String,
}

impl WidgetConfig {
    pub fn parse(v: &Value) -> WidgetConfig {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
}

// ---------- CRUD ----------

pub async fn list_dashboards(pool: &PgPool, base_id: Uuid) -> Result<Vec<DashboardRow>, AppError> {
    let rows = sqlx::query_as::<_, DashboardRow>(
        "select * from dashboards where base_id = $1 order by created_at",
    )
    .bind(base_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn load_dashboard(pool: &PgPool, id: Uuid) -> Result<Option<DashboardRow>, AppError> {
    let row = sqlx::query_as::<_, DashboardRow>("select * from dashboards where id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn create_dashboard(
    pool: &PgPool,
    base_id: Uuid,
    name: &str,
    user: Uuid,
) -> Result<Uuid, AppError> {
    let id: Uuid = sqlx::query_scalar(
        "insert into dashboards (base_id, name, created_by) values ($1, $2, $3) returning id",
    )
    .bind(base_id)
    .bind(name)
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn delete_dashboard(pool: &PgPool, id: Uuid) -> Result<bool, AppError> {
    let res = sqlx::query("delete from dashboards where id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_widgets(pool: &PgPool, dashboard_id: Uuid) -> Result<Vec<WidgetRow>, AppError> {
    let rows = sqlx::query_as::<_, WidgetRow>(
        "select * from dash_widgets where dashboard_id = $1 order by position, created_at",
    )
    .bind(dashboard_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn load_widget(pool: &PgPool, id: Uuid) -> Result<Option<WidgetRow>, AppError> {
    let row = sqlx::query_as::<_, WidgetRow>("select * from dash_widgets where id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// Tạo / sửa widget; position tự tăng cuối danh sách khi tạo mới.
pub async fn save_widget(
    pool: &PgPool,
    dashboard_id: Uuid,
    id: Option<Uuid>,
    kind: &str,
    config: &Value,
    span: i32,
) -> Result<Uuid, AppError> {
    let id = match id {
        Some(id) => {
            sqlx::query(
                "update dash_widgets set kind = $3, config = $4, span = $5, updated_at = now()
                 where id = $1 and dashboard_id = $2",
            )
            .bind(id)
            .bind(dashboard_id)
            .bind(kind)
            .bind(config)
            .bind(span)
            .execute(pool)
            .await?;
            id
        }
        None => {
            let pos: i32 = sqlx::query_scalar(
                "select coalesce(max(position), -1) + 1 from dash_widgets where dashboard_id = $1",
            )
            .bind(dashboard_id)
            .fetch_one(pool)
            .await?;
            sqlx::query_scalar(
                "insert into dash_widgets (dashboard_id, kind, config, position, span)
                 values ($1, $2, $3, $4, $5) returning id",
            )
            .bind(dashboard_id)
            .bind(kind)
            .bind(config)
            .bind(pos)
            .bind(span)
            .fetch_one(pool)
            .await?
        }
    };
    Ok(id)
}

pub async fn delete_widget(pool: &PgPool, id: Uuid, dashboard_id: Uuid) -> Result<bool, AppError> {
    let res = sqlx::query("delete from dash_widgets where id = $1 and dashboard_id = $2")
        .bind(id)
        .bind(dashboard_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// Một báo cáo của dashboard — `None` khi id không thuộc dashboard.
pub async fn report_of(
    pool: &PgPool,
    dashboard_id: Uuid,
    report_id: Uuid,
) -> Result<Option<ReportRow>, AppError> {
    let row = sqlx::query_as::<_, ReportRow>(
        "select * from dash_reports where id = $1 and dashboard_id = $2",
    )
    .bind(report_id)
    .bind(dashboard_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

// ---------- bố cục theo người ----------

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct DashPrefs {
    #[serde(default)]
    pub layout: Vec<LayoutItem>,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct LayoutItem {
    pub id: Uuid,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub w: i32,
    #[serde(default)]
    pub h: i32,
}

#[allow(dead_code)] // soạn sẵn cho tuỳ chọn hiển thị dashboard theo người dùng
pub async fn get_dash_prefs(
    pool: &PgPool,
    user: Uuid,
    dashboard_id: Uuid,
) -> Result<DashPrefs, AppError> {
    let prefs: Option<Value> =
        sqlx::query_scalar("select prefs from dash_prefs where user_id = $1 and dashboard_id = $2")
            .bind(user)
            .bind(dashboard_id)
            .fetch_optional(pool)
            .await?;
    Ok(prefs
        .as_ref()
        .and_then(|p| serde_json::from_value(p.clone()).ok())
        .unwrap_or_default())
}

pub async fn set_dash_prefs(
    pool: &PgPool,
    user: Uuid,
    dashboard_id: Uuid,
    prefs: &DashPrefs,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into dash_prefs (user_id, dashboard_id, prefs, updated_at)
         values ($1, $2, $3, now())
         on conflict (user_id, dashboard_id) do update set prefs = $3, updated_at = now()",
    )
    .bind(user)
    .bind(dashboard_id)
    .bind(serde_json::to_value(prefs)?)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- tổng hợp ----------

/// Một điểm dữ liệu của chart.
#[derive(Clone, serde::Serialize)]
pub struct Point {
    pub label: String,
    pub value: f64,
}

/// Kết quả tổng hợp một widget.
#[derive(Default, serde::Serialize)]
pub struct WidgetData {
    pub stat: f64,
    #[serde(default)]
    pub points: Vec<Point>,
    #[serde(default)]
    pub rows: Vec<Point>,
    pub computed_at: DateTime<Utc>,
    #[serde(default)]
    pub rows_scanned: i64,
    #[serde(default)]
    pub precomputed: bool,
    #[serde(default)]
    pub tables: i64,
    #[serde(default)]
    pub e2ee: bool,
}

/// Bộ lọc hiệu dụng: bộ lọc view (G4) + bộ lọc đè của widget, ghép AND.
fn effective_filters(view_cfg: &ViewConfig, wc: &WidgetConfig) -> Vec<FilterCond> {
    let mut all = view_cfg.filters.clone();
    all.extend(wc.filters.iter().cloned());
    all
}

/// Bind một giá trị lọc vào truy vấn — cùng quy tắc với data.rs, viết
/// generic qua `Fn` để không phải kèm 2 generic của sqlx::Query ở chữ ký.
fn bind_one<'q>(
    q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    v: &Value,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match v {
        Value::String(s) => q.bind(s.clone()),
        Value::Number(n) => q.bind(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => q.bind(*b),
        Value::Null => q.bind(Option::<String>::None),
        _ => q.bind(v.to_string()),
    }
}

fn where_clause(conds: &str) -> String {
    if conds.is_empty() {
        "deleted_at is null".into()
    } else {
        format!("deleted_at is null and ({conds})")
    }
}

/// Hàm SQL: count không cần cột; còn lại cast an toàn theo kiểu PG.
fn agg_expr(func: &str, col: &str, pg_type: &str) -> Result<String, String> {
    Ok(match func {
        "count" | "" => "count(*)".into(),
        "sum" => format!("coalesce(sum({col}::{pg_type}), 0)"),
        "avg" => format!("coalesce(avg({col}::{pg_type}), 0)"),
        "min" => format!("coalesce(min({col}::{pg_type}), 0)"),
        "max" => format!("coalesce(max({col}::{pg_type}), 0)"),
        _ => return Err(format!("hàm tổng hợp {func} không hỗ trợ")),
    })
}

fn date_bucket(granularity: &str, col: &str) -> Result<String, String> {
    Ok(match granularity {
        "day" | "" => format!("to_char({col}, 'YYYY-MM-DD')"),
        "month" => format!("to_char({col}, 'YYYY-MM')"),
        "year" => format!("to_char({col}, 'YYYY')"),
        _ => return Err(format!("bước thời gian {granularity} không hỗ trợ")),
    })
}

/// Chạy truy vấn trả các hàng (label, value); dùng cho group / time / top.
/// `select` đã chứa cột label + value; `order` sắp theo cột gốc.
async fn fetch_points(
    pool: &PgPool,
    schema: &TableSchema,
    filters: &[FilterCond],
    select: String,
    order: String,
    limit: i64,
) -> Result<Vec<Point>, AppError> {
    fetch_points_grouped(pool, schema, filters, select, "1", order, limit).await
}

/// Như `fetch_points` nhưng nhóm theo biểu thức `group`; `order` phải là một
/// biểu thức đã nằm trong GROUP BY, nếu không Postgres báo 42803.
async fn fetch_points_grouped(
    pool: &PgPool,
    schema: &TableSchema,
    filters: &[FilterCond],
    select: String,
    group: &str,
    order: String,
    limit: i64,
) -> Result<Vec<Point>, AppError> {
    let physical = &schema.table.physical_name;
    let (conds, binds) = data::filter_where(schema, filters).map_err(|e| AppError(anyhow!(e)))?;
    let sql = format!(
        "select {select} from {physical} where {} group by {group} {order} limit {limit}",
        where_clause(&conds)
    );
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for b in &binds {
        q = bind_one(q, b);
    }
    let rows = q.fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|row| Point {
            label: row
                .try_get::<Option<String>, _>("label")
                .ok()
                .flatten()
                .unwrap_or_else(|| "(Trống)".into()),
            value: row.try_get::<f64, _>("value").unwrap_or(0.0),
        })
        .collect())
}

/// Truy vấn vô nhóm: một số duy nhất (stat / số dòng quét).
async fn aggregate_scalar(
    pool: &PgPool,
    schema: &TableSchema,
    filters: &[FilterCond],
    expr: &str,
) -> Result<f64, AppError> {
    let physical = &schema.table.physical_name;
    let (conds, binds) = data::filter_where(schema, filters).map_err(|e| AppError(anyhow!(e)))?;
    let sql = format!(
        "select ({expr})::float8 as v from {physical} where {}",
        where_clause(&conds)
    );
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for b in &binds {
        q = bind_one(q, b);
    }
    let rows = q.fetch_all(pool).await?;
    Ok(rows
        .first()
        .and_then(|r| r.try_get::<f64, _>("v").ok())
        .unwrap_or(0.0))
}

/// Bind một giá trị JSON vào query — cùng quy tắc bind của data.rs.
/// Macro nội bộ vì sqlx::Query cần 2 generic; mỗi call-site tự khai.
/// Tổng hợp một widget. Trả lỗi thân thiện nếu cấu hình thiếu trường.
pub async fn compute_widget(pool: &PgPool, w: &WidgetRow) -> Result<WidgetData, AppError> {
    let wc = WidgetConfig::parse(&w.config);
    let Some(table_id) = wc.table_id else {
        return Err(AppError(anyhow!("widget chưa chọn bảng")));
    };
    let schema = data::load_schema(pool, table_id)
        .await?
        .ok_or_else(|| AppError(anyhow!("bảng của widget không tồn tại")))?;
    let view_cfg = match wc.view_id {
        Some(vid) => {
            let v = views::load_view(pool, vid).await?;
            // 2.10: view của bảng khác dù cùng base vẫn có field trùng key —
            // filter áp lạc bảng, tổng hợp sai lặng lẽ. Chỉ nhận filter từ
            // view cùng bảng; khác bảng bỏ filter view (dùng filter widget).
            match v {
                Some(v) if v.table_id == table_id => {
                    ViewConfig::parse(&v.config).unwrap_or_default()
                }
                _ => ViewConfig::default(),
            }
        }
        None => ViewConfig::default(),
    };
    let filters = effective_filters(&view_cfg, &wc);
    let mut wd = WidgetData {
        computed_at: Utc::now(),
        tables: 1,
        ..Default::default()
    };

    // count không cần trường; sum/avg/min/max phải có trường số — trước đây
    // trường rỗng rơi về id::uuid và sum(id::uuid) làm hỏng cả truy vấn.
    let func_of = || {
        if wc.func.is_empty() {
            "count"
        } else {
            wc.func.as_str()
        }
    };
    let value_col = |key: &str| -> Result<(String, &'static str), AppError> {
        if key.is_empty() {
            if func_of() == "count" {
                Ok(("id".into(), "uuid"))
            } else {
                Err(AppError(anyhow!(
                    "sum/avg/min/max cần chọn trường giá trị cho widget"
                )))
            }
        } else {
            data::aggregate_col_typed(&schema, key).map_err(|e| AppError(anyhow!(e)))
        }
    };

    match w.kind.as_str() {
        "stat" => {
            let (col, pg_type) = value_col(&wc.field)?;
            let expr = agg_expr(func_of(), &col, pg_type).map_err(|e| AppError(anyhow!(e)))?;
            wd.stat = aggregate_scalar(pool, &schema, &filters, &expr).await?;
            wd.rows_scanned = aggregate_scalar(pool, &schema, &filters, "count(*)").await? as i64;
        }
        "bar" | "hbar" => {
            let (gcol, gtype) =
                data::aggregate_col_typed(&schema, &wc.group).map_err(|e| AppError(anyhow!(e)))?;
            let (vcol, vtype) = value_col(&wc.field)?;
            let expr = agg_expr(func_of(), &vcol, vtype).map_err(|e| AppError(anyhow!(e)))?;
            let sel = format!("{}::text as label, ({expr})::float8 as value", gcol);
            // 2.9: sắp theo GIÁ TRỊ tổng hợp giảm dần (Top-N thật), không
            // phải theo nhãn — trước đây "top khách hàng" trả nhóm đứng đầu
            // alphabet. Nhãn phụ chỉ để deterministic.
            let group = format!("{gcol}::text, {gcol}::{gtype}");
            let ord = "order by value desc, label asc".into();
            wd.points =
                fetch_points_grouped(pool, &schema, &filters, sel, &group, ord, MAX_BUCKETS)
                    .await?;
            wd.stat = wd.points.iter().map(|p| p.value).sum();
        }
        "time" => {
            let (dcol, _dtype) = data::aggregate_col_typed(&schema, &wc.date_field)
                .map_err(|e| AppError(anyhow!(e)))?;
            let bucket = date_bucket(&wc.granularity, &dcol).map_err(|e| AppError(anyhow!(e)))?;
            let (vcol, vtype) = value_col(&wc.field)?;
            let expr = agg_expr(func_of(), &vcol, vtype).map_err(|e| AppError(anyhow!(e)))?;
            let sel = format!("{bucket} as label, ({expr})::float8 as value");
            wd.points = fetch_points(
                pool,
                &schema,
                &filters,
                sel,
                "order by 1".into(),
                MAX_BUCKETS * 2,
            )
            .await?;
            wd.stat = wd.points.iter().map(|p| p.value).sum();
        }
        "pie" => {
            let (gcol, gtype) =
                data::aggregate_col_typed(&schema, &wc.group).map_err(|e| AppError(anyhow!(e)))?;
            let group = format!("{gcol}::text, {gcol}::{gtype}");
            let sel = format!("{}::text as label, count(*)::float8 as value", gcol);
            // 2.9: pie cũng xếp theo giá trị giảm dần.
            let ord = "order by value desc, label asc".into();
            wd.points =
                fetch_points_grouped(pool, &schema, &filters, sel, &group, ord, MAX_BUCKETS)
                    .await?;
            wd.stat = wd.points.iter().map(|p| p.value).sum();
        }
        "table" => {
            let (gcol, gtype) =
                data::aggregate_col_typed(&schema, &wc.group).map_err(|e| AppError(anyhow!(e)))?;
            let (vcol, vtype) = value_col(&wc.field)?;
            let expr = agg_expr(func_of(), &vcol, vtype).map_err(|e| AppError(anyhow!(e)))?;
            let n = if wc.top <= 0 { 10 } else { wc.top };
            let n = n.clamp(TOP_N_RANGE.0, TOP_N_RANGE.1);
            let group = format!("{gcol}::text, {gcol}::{gtype}");
            let sel = format!("{}::text as label, ({expr})::float8 as value", gcol);
            // 2.9: Top-N theo giá trị giảm dần — nghĩa thật của "top".
            let ord = "order by value desc, label asc".into();
            wd.rows = fetch_points_grouped(pool, &schema, &filters, sel, &group, ord, n).await?;
            wd.stat = wd.rows.iter().map(|p| p.value).sum();
        }
        other => return Err(AppError(anyhow!("loại widget {other} không hỗ trợ"))),
    }
    Ok(wd)
}

// ---------- SVG render ----------

const CHART_COLORS: [&str; 10] = [
    "#e11d48", "#d97706", "#ca8a04", "#16a34a", "#0d9488", "#0891b2", "#2563eb", "#7c3aed",
    "#db2777", "#65a30d",
];
const ACCENT: &str = "#2563eb";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Định dạng số hiển thị: ngắn để vừa trục, giữ 1 chữ số thập phân khi cần.
pub fn fmt_num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if a >= 1_000_000_000.0 {
        format!("{:.1} tỷ", v / 1_000_000_000.0)
    } else if a >= 1_000_000.0 {
        format!("{:.1} tr", v / 1_000_000.0)
    } else if a >= 10_000.0 {
        format!("{:.1} nghìn", v / 1_000.0)
    } else if a.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{:.1}", v)
    }
}

/// Cột đứng: trục Y 4 vạch, nhãn nhóm cắt bớt khi dài.
pub fn render_bar(w: &WidgetData, title: &str) -> String {
    let (w_px, h_px) = (560, 300);
    let m_left = 56;
    let m_bottom = 46;
    let m_top = 34;
    let plot_w = w_px - m_left - 12;
    let plot_h = h_px - m_top - m_bottom;
    let max = w
        .points
        .iter()
        .map(|p| p.value)
        .fold(0.0f64, f64::max)
        .max(1.0);
    let n = w.points.len().max(1) as f64;
    let gap = plot_w as f64 / n;
    let bw = (gap * 0.68).max(10.0);

    let mut s = svg_open(w_px, h_px, title);
    s.push_str(&grid_y(m_left, plot_w, m_top, plot_h, max));
    s.push_str(&axis_x(m_left, m_top + plot_h, plot_w));
    for (i, p) in w.points.iter().enumerate() {
        let x = m_left as f64 + gap * i as f64 + (gap - bw) / 2.0;
        let h_bar = ((p.value / max) * plot_h as f64).max(1.5);
        let y = m_top as f64 + plot_h as f64 - h_bar;
        s.push_str(&format!(
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{bw:.1}\" height=\"{h_bar:.1}\" rx=\"3\" fill=\"{}\"><title>{}</title></rect>",
            x, y,
            CHART_COLORS[i % CHART_COLORS.len()],
            esc(&format!("{}: {}", p.label, fmt_num(p.value)))
        ));
        s.push_str(&tick_label(
            x + bw / 2.0,
            m_top + plot_h + 16,
            &p.label,
            gap,
        ));
    }
    s.push_str("</svg>");
    s
}

/// Thanh ngang — tốt cho nhãn nhóm dài.
pub fn render_hbar(w: &WidgetData, title: &str) -> String {
    let (w_px, h_px) = (560, 320);
    let m_left = 150;
    let m_right = 70;
    let m_top = 34;
    let rows = w.points.len().max(1);
    let row_h = 30.0;
    let plot_h = (rows as f64 * row_h).min((h_px - m_top - 20) as f64);
    let plot_w = w_px as f64 - m_left as f64 - m_right as f64;
    let max = w
        .points
        .iter()
        .map(|p| p.value)
        .fold(0.0f64, f64::max)
        .max(1.0);

    let mut s = svg_open(w_px, h_px, title);
    for (i, p) in w.points.iter().enumerate() {
        let y = m_top as f64 + i as f64 * (plot_h / rows as f64) + 4.0;
        let bw = ((p.value / max) * plot_w).max(2.0);
        s.push_str(&format!(
            "<rect x=\"{}\" y=\"{y:.1}\" width=\"{bw:.1}\" height=\"16\" rx=\"3\" fill=\"{}\"><title>{}</title></rect>",
            m_left + 6,
            CHART_COLORS[i % CHART_COLORS.len()],
            esc(&format!("{}: {}", p.label, fmt_num(p.value)))
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{:.1}\" text-anchor=\"end\" dominant-baseline=\"middle\" class=\"zb-ax\">{}</text>",
            m_left - 8,
            y + 8.0,
            esc(&truncate(&p.label, 18))
        ));
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" dominant-baseline=\"middle\" class=\"zb-val\">{}</text>",
            m_left as f64 + 6.0 + bw + 6.0,
            y + 8.0,
            fmt_num(p.value)
        ));
    }
    s.push_str("</svg>");
    s
}

/// Chuỗi thời gian: đường liền qua các bucket, chấm ở mỗi điểm.
pub fn render_time(w: &WidgetData, title: &str) -> String {
    let (w_px, h_px) = (560, 300);
    let m_left = 56;
    let m_bottom = 46;
    let m_top = 34;
    let plot_w = w_px - m_left - 16;
    let plot_h = h_px - m_top - m_bottom;
    let pts = &w.points;
    let max = pts.iter().map(|p| p.value).fold(0.0f64, f64::max).max(1.0);
    let n = pts.len().max(2) as f64;
    let step = plot_w as f64 / (n - 1.0);

    let mut s = svg_open(w_px, h_px, title);
    s.push_str(&grid_y(m_left, plot_w, m_top, plot_h, max));
    s.push_str(&axis_x(m_left, m_top + plot_h, plot_w));
    let xy = |i: usize| -> (f64, f64) {
        let x = m_left as f64 + step * i as f64;
        let y = m_top as f64 + plot_h as f64 - ((pts[i].value / max) * plot_h as f64).max(1.5);
        (x, y)
    };
    if pts.len() >= 2 {
        let d: Vec<String> = pts
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let (x, y) = xy(i);
                format!("{x:.1},{y:.1}")
            })
            .collect();
        s.push_str(&format!(
            "<polyline points=\"{}\" fill=\"none\" stroke=\"{ACCENT}\" stroke-width=\"2\"/>",
            d.join(" ")
        ));
    }
    for (i, p) in pts.iter().enumerate() {
        let (x, y) = xy(i);
        s.push_str(&format!(
            "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"3.2\" fill=\"{ACCENT}\"><title>{}</title></circle>",
            esc(&format!("{}: {}", p.label, fmt_num(p.value)))
        ));
        if i == 0 || i == pts.len() - 1 || pts.len() <= 8 {
            s.push_str(&tick_label(
                x,
                m_top + plot_h + 16,
                &p.label,
                step.max(60.0),
            ));
        }
    }
    s.push_str("</svg>");
    s
}

/// Tỉ lệ: vành khuyên + chú giải bên phải.
pub fn render_pie(w: &WidgetData, title: &str) -> String {
    let (_w_px, _h_px) = (560, 300);
    let total: f64 = w.points.iter().map(|p| p.value).sum::<f64>().max(1.0);
    let cx = 130.0;
    let cy = 160.0;
    let r = 92.0;
    let mut s = svg_open(560, 300, title);
    let mut acc = -std::f64::consts::FRAC_PI_2;
    let mut legend = String::new();
    for (i, p) in w.points.iter().enumerate() {
        let frac = p.value / total;
        let a0 = acc;
        let a1 = acc + frac * std::f64::consts::TAU;
        acc = a1;
        if frac <= 0.0 {
            continue;
        }
        let large = if a1 - a0 > std::f64::consts::PI { 1 } else { 0 };
        let x0 = cx + r * a0.cos();
        let y0 = cy + r * a0.sin();
        let x1 = cx + r * a1.cos();
        let y1 = cy + r * a1.sin();
        s.push_str(&format!(
            "<path d=\"M{cx:.0},{cy:.0} L{x0:.1},{y0:.1} A{r:.0},{r:.0} 0 {large} 1 {x1:.1},{y1:.1} Z\" fill=\"{}\"><title>{}</title></path>",
            CHART_COLORS[i % CHART_COLORS.len()],
            esc(&format!("{}: {} ({:.0}%)", p.label, fmt_num(p.value), frac * 100.0))
        ));
        let ly = 60.0 + i as f64 * 24.0;
        legend.push_str(&format!(
            "<rect x=\"290\" y=\"{ly:.0}\" width=\"12\" height=\"12\" rx=\"2\" fill=\"{}\"/>",
            CHART_COLORS[i % CHART_COLORS.len()]
        ));
        legend.push_str(&format!(
            "<text x=\"310\" y=\"{:.0}\" dominant-baseline=\"middle\" class=\"zb-ax\">{} — {} ({:.0}%)</text>",
            ly + 6.0,
            esc(&truncate(&p.label, 22)),
            fmt_num(p.value),
            frac * 100.0
        ));
    }
    s.push_str("<circle cx=\"130\" cy=\"160\" r=\"52\" fill=\"#fff\"/>");
    s.push_str(&legend);
    s.push_str(&format!(
        "<text x=\"130\" y=\"160\" text-anchor=\"middle\" dominant-baseline=\"middle\" class=\"zb-stat\">{}</text>",
        esc(&fmt_num(total))
    ));
    s.push_str("</svg>");
    s
}

fn svg_open(w: i32, h: i32, title: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" role=\"img\" class=\"zb-chart\">\
         <text x=\"12\" y=\"22\" class=\"zb-title\">{}</text>",
        esc(title)
    )
}

fn grid_y(left: i32, plot_w: i32, top: i32, plot_h: i32, max: f64) -> String {
    let mut s = String::new();
    for i in 0..=4i32 {
        let y = top + plot_h - (plot_h as f64 / 4.0 * i as f64) as i32;
        let v = max / 4.0 * i as f64;
        s.push_str(&format!(
            "<line x1=\"{left}\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\" class=\"zb-grid-line\"/>",
            left + plot_w
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" dominant-baseline=\"middle\" class=\"zb-ax\">{}</text>",
            left - 8,
            y,
            fmt_num(v)
        ));
    }
    s
}

fn axis_x(left: i32, y: i32, plot_w: i32) -> String {
    format!(
        "<line x1=\"{left}\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\" class=\"zb-axis\"/>",
        left + plot_w
    )
}

fn tick_label(x: f64, y: i32, label: &str, slot: f64) -> String {
    let shown = if slot < 60.0 {
        truncate(label, 6)
    } else {
        truncate(label, 12)
    };
    format!(
        "<text x=\"{x:.1}\" y=\"{y}\" text-anchor=\"middle\" class=\"zb-ax\">{}</text>",
        esc(&shown)
    )
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

// ---------- pre-aggregation ----------

/// Đọc số dòng sống của một bảng, ghi lại vào `dash_table_stats`.
#[allow(dead_code)] // dùng cho kiểm tra sức khoẻ bảng lớn
pub async fn table_live_count(pool: &PgPool, schema: &TableSchema) -> Result<i64, AppError> {
    let physical = &schema.table.physical_name;
    let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "select count(*) from {physical} where deleted_at is null"
    )))
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into dash_table_stats (table_id, live_count, changed_at, checked_at)
         values ($1, $2, now(), now())
         on conflict (table_id) do update
         set live_count = $2, checked_at = now()",
    )
    .bind(schema.table.id)
    .bind(n)
    .execute(pool)
    .await?;
    Ok(n)
}

/// Số dòng sống còn đúng hạn (10 phút) trong `dash_table_stats`.
pub async fn cached_live_count(pool: &PgPool, table_id: Uuid) -> Result<Option<i64>, AppError> {
    let row: Option<(i64,)> = sqlx::query_as(
        "select live_count from dash_table_stats
         where table_id = $1 and checked_at > now() - interval '10 minutes'",
    )
    .bind(table_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(n,)| n))
}

/// Lưu kết quả tổng hợp vào `dash_aggregates` (xoá cũ, chèn mới).
pub async fn store_aggregates(
    pool: &PgPool,
    widget_id: Uuid,
    wd: &WidgetData,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query("delete from dash_aggregates where widget_id = $1")
        .bind(widget_id)
        .execute(&mut *tx)
        .await?;
    let all: Vec<&Point> = wd.points.iter().chain(wd.rows.iter()).collect();
    if all.is_empty() {
        sqlx::query(
            "insert into dash_aggregates (widget_id, bucket, value, rows_count, computed_at)
             values ($1, '', $2, $3, $4)",
        )
        .bind(widget_id)
        .bind(wd.stat)
        .bind(wd.rows_scanned)
        .bind(wd.computed_at)
        .execute(&mut *tx)
        .await?;
    } else {
        for p in all {
            sqlx::query(
                "insert into dash_aggregates (widget_id, bucket, value, rows_count, computed_at)
                 values ($1, $2, $3, $4, $5)
                 on conflict (widget_id, bucket) do update
                 set value = $3, rows_count = $4, computed_at = $5",
            )
            .bind(widget_id)
            .bind(&p.label)
            .bind(p.value)
            .bind(wd.rows_scanned)
            .bind(wd.computed_at)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Đọc kết quả tính sẵn; bucket rỗng = giá trị stat.
pub async fn load_aggregates(
    pool: &PgPool,
    widget_id: Uuid,
) -> Result<Option<WidgetData>, AppError> {
    let rows: Vec<(String, f64, i64, DateTime<Utc>)> = sqlx::query_as(
        "select bucket, value, rows_count, computed_at from dash_aggregates
         where widget_id = $1 order by bucket",
    )
    .bind(widget_id)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    // 2.8: đọc theo loại widget — table đọc vào `rows`, bar/hbar/pie/time
    // đọc vào `points` (trước đây chỉ điền stat + rows nên widget bảng lớn
    // hiển thị chart rỗng dù aggregate đã lưu đầy đủ).
    let kind = load_widget(pool, widget_id)
        .await?
        .map(|w| w.kind)
        .unwrap_or_default();
    let is_table = kind == "table";
    let mut wd = WidgetData {
        computed_at: rows[0].3,
        rows_scanned: rows[0].2,
        precomputed: true,
        ..Default::default()
    };
    for (bucket, value, _, _) in rows {
        if bucket.is_empty() {
            wd.stat = value;
        } else if is_table {
            wd.rows.push(Point {
                label: bucket,
                value,
            });
        } else {
            // bar / hbar / pie / time: bucket đã sắp đúng thứ tự khi lưu
            // (theo giá trị / theo thời gian) — giữ nguyên vị trí.
            wd.points.push(Point {
                label: bucket,
                value,
            });
        }
    }
    Ok(Some(wd))
}

// ---------- snapshot ----------

pub async fn insert_snapshot(
    pool: &PgPool,
    dashboard_id: Uuid,
    format: &str,
    checksum: &str,
    size: i64,
    user: Option<Uuid>,
) -> Result<Uuid, AppError> {
    let id: Uuid = sqlx::query_scalar(
        "insert into dash_snapshots (dashboard_id, format, checksum, size, created_by)
         values ($1, $2, $3, $4, $5) returning id",
    )
    .bind(dashboard_id)
    .bind(format)
    .bind(checksum)
    .bind(size)
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

// ---------- báo cáo định kỳ ----------

#[derive(sqlx::FromRow)]
// created_by chưa đọc ở UI — giữ khớp cột bảng.
#[allow(dead_code)]
pub struct ReportRow {
    pub id: Uuid,
    pub dashboard_id: Uuid,
    #[sqlx(default)]
    pub created_by: Uuid,
    pub recipients: String,
    pub schedule: String,
    #[sqlx(default)]
    pub hour: i32,
    #[sqlx(default)]
    pub last_sent_at: Option<DateTime<Utc>>,
    #[sqlx(default)]
    pub last_attempt_at: Option<DateTime<Utc>>,
    #[sqlx(default)]
    pub last_error: String,
    #[sqlx(default)]
    pub is_active: bool,
}

pub async fn list_reports(pool: &PgPool, dashboard_id: Uuid) -> Result<Vec<ReportRow>, AppError> {
    let rows = sqlx::query_as::<_, ReportRow>(
        "select * from dash_reports where dashboard_id = $1 order by created_at",
    )
    .bind(dashboard_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_report(
    pool: &PgPool,
    dashboard_id: Uuid,
    created_by: Uuid,
    recipients: &str,
    schedule: &str,
    hour: i32,
) -> Result<Uuid, AppError> {
    let id: Uuid = sqlx::query_scalar(
        "insert into dash_reports (dashboard_id, created_by, recipients, schedule, hour)
         values ($1, $2, $3, $4, $5) returning id",
    )
    .bind(dashboard_id)
    .bind(created_by)
    .bind(recipients)
    .bind(schedule)
    .bind(hour)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn delete_report(pool: &PgPool, id: Uuid) -> Result<bool, AppError> {
    let res = sqlx::query("delete from dash_reports where id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn toggle_report(pool: &PgPool, id: Uuid) -> Result<bool, AppError> {
    let active: bool = sqlx::query_scalar(
        "update dash_reports set is_active = not is_active where id = $1 returning is_active",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    Ok(active)
}

/// Báo cáo đến hạn gửi trong giờ UTC hiện tại (worker gọi mỗi 20 giây).
pub async fn due_reports(pool: &PgPool, now: DateTime<Utc>) -> Result<Vec<ReportRow>, AppError> {
    let rows = sqlx::query_as::<_, ReportRow>(
        "select * from dash_reports
         where is_active
           and (last_sent_at is null
                or (schedule = 'daily' and last_sent_at < date_trunc('day', $1::timestamptz))
                or (schedule = 'weekly' and last_sent_at < $1::timestamptz - interval '7 days')
                or (schedule = 'monthly' and last_sent_at < $1::timestamptz - interval '30 days'))
           and extract(hour from $1::timestamptz) = hour
           and (last_attempt_at is null or last_attempt_at < $1::timestamptz - interval '1 hour')
         order by created_at",
    )
    .bind(now)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[allow(dead_code)] // soạn cho luồng ghi nhận gửi báo cáo thất bại
pub async fn mark_report_sent(pool: &PgPool, id: Uuid, err: &str) -> Result<(), AppError> {
    sqlx::query(
        "update dash_reports
         set last_sent_at = now(), last_attempt_at = now(), last_error = $2 where id = $1",
    )
    .bind(id)
    .bind(err)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------- test ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn pts(vals: &[(&str, f64)]) -> WidgetData {
        WidgetData {
            stat: vals.iter().map(|(_, v)| v).sum(),
            points: vals
                .iter()
                .map(|(l, v)| Point {
                    label: l.to_string(),
                    value: *v,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn svg_bar_co_diem_va_khoang_trang() {
        let w = pts(&[("A", 10.0), ("B", 24.5), ("C", 3.0)]);
        let svg = render_bar(&w, "Doanh thu theo khu vực");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
        assert!(svg.contains("Doanh thu"));
        assert!(svg.contains("rect"));
        assert!(!svg.contains("NaN"));
        assert!(!svg.contains("undefined"));
    }

    #[test]
    fn svg_hbar_co_nhan_va_gia_tri() {
        let w = pts(&[("Danh mục dài tên", 12.0), ("Ngắn", 5.0)]);
        let svg = render_hbar(&w, "Thanh ngang");
        assert!(svg.contains("rect"));
        assert!(svg.contains("zb-val"));
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn svg_time_duong_2_diem_tro_len() {
        let w = pts(&[
            ("2026-12-01", 4.0),
            ("2026-12-02", 9.0),
            ("2026-12-03", 6.0),
        ]);
        let svg = render_time(&w, "Xu hướng");
        assert!(svg.contains("polyline"));
        assert!(svg.contains("circle"));
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn svg_pie_tong_va_phan_tram() {
        let w = pts(&[("Nội bộ", 70.0), ("Ngoài", 30.0)]);
        let svg = render_pie(&w, "Tỉ lệ");
        assert!(svg.contains("path"));
        assert!(svg.contains("70"));
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn fmt_num_ngan_gon() {
        assert_eq!(fmt_num(0.0), "0");
        assert_eq!(fmt_num(9.0), "9");
        assert_eq!(fmt_num(1234.0), "1234");
        assert_eq!(fmt_num(98765.0), "98.8 nghìn");
        assert_eq!(fmt_num(-0.5), "-0.5");
    }

    #[test]
    fn truncate_cot_chu_dai() {
        assert_eq!(truncate("Sản phẩm dài tên", 6), "Sản ph…");
        assert_eq!(truncate("Ngắn", 10), "Ngắn");
    }

    #[test]
    fn escape_svg_chu_dac_biet() {
        assert_eq!(esc("a<b>&\"c\""), "a&lt;b&gt;&amp;&quot;c&quot;");
    }

    #[test]
    fn widget_config_parse_json_day_du() {
        let cfg = serde_json::json!({
            "table_id": Uuid::new_v4(),
            "func": "sum",
            "field": "gia",
            "group": "nhom",
            "granularity": "month",
            "last_days": 30,
            "top": 10,
            "title": "Tổng doanh thu"
        });
        let wc = WidgetConfig::parse(&cfg);
        assert_eq!(wc.func, "sum");
        assert_eq!(wc.granularity, "month");
        assert_eq!(wc.last_days, 30);
        assert_eq!(wc.title, "Tổng doanh thu");
    }

    #[test]
    fn dash_prefs_roundtrip() {
        let p = DashPrefs {
            layout: vec![LayoutItem {
                id: Uuid::new_v4(),
                x: 0,
                y: 0,
                w: 2,
                h: 1,
            }],
        };
        let v = serde_json::to_value(&p).unwrap();
        let back: DashPrefs = serde_json::from_value(v).unwrap();
        assert_eq!(back.layout.len(), 1);
        assert_eq!(back.layout[0].w, 2);
    }
}
