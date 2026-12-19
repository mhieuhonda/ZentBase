//! Trang web của G9: Notes, Calendar, Photos — cùng tầng nghiệp vụ với REST API.
//!
//! Notes soạn markdown với render an toàn (escape trước khi thay thế);
//! Calendar hiển thị theo tháng, nhập / xuất iCal; Photos đọc ảnh từ kho tệp
//! qua thumbnail pipeline của G5. Mọi link chia sẻ công khai dùng pattern
//! hash-token như G5 (`/n/`, `/e/`, `/a/`).

use std::collections::HashMap;

use axum::extract::{Multipart, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use chrono::{Datelike, Duration, TimeZone, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::apps;
use crate::authz::{self, CurrentUser};
use crate::error::AppError;
use crate::files;
use crate::state::AppState;
use crate::templates::{
    AlbumPublicTemplate, AlbumView, CalendarPageTemplate, EventSharePublicTemplate, HtmlTemplate,
    MessagePageTemplate, NoteSharePublicTemplate, NoteView, NotesPageTemplate, PhotoItem,
    PhotosPageTemplate, UserView,
};

// ---------- trợ giúp ----------

fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u
            .role_name
            .clone()
            .unwrap_or_else(|| "Thành viên".to_owned()),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".to_owned()),
        can_manage_members: current.can(authz::MEMBER_MANAGE),
        can_read_audit: current.can(authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

fn not_found_page() -> Response {
    (
        StatusCode::NOT_FOUND,
        HtmlTemplate(crate::templates::NotFoundTemplate),
    )
        .into_response()
}

/// Trang thông báo kết quả (thành công / lỗi) rồi quay lại.
fn status_page(user: &CurrentUser, title: &str, message: &str, back: &str) -> Response {
    (
        StatusCode::OK,
        HtmlTemplate(MessagePageTemplate {
            user: user_view(user),
            title: title.to_owned(),
            message: message.to_owned(),
            back_url: back.to_owned(),
        }),
    )
        .into_response()
}

/// URL-encode tối giản cho tham số query.
fn urlencoding_simple(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn back_with(base: &str, key: &str, value: &str) -> Response {
    Redirect::to(&format!("{base}&{key}={}", urlencoding_simple(value))).into_response()
}

// ---------- Notes: markdown ----------

/// Chuyển markdown tối giản sang HTML an toàn: đầu đề, danh sách, **đậm**,
/// *nghiêng*, `code`, [liên kết](url), đoạn văn. Toàn bộ HTML trong nguồn
/// được escape trước khi áp cú pháp — không có đường nào chèn thẻ tuỳ ý.
pub fn render_markdown(src: &str) -> String {
    let escape = |s: &str| -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };

    // Cú pháp inline: `code`, **đậm**, *nghiêng*, [văn](url an toàn).
    let inline = |raw: &str| -> String {
        let s = escape(raw);
        let mut out = String::with_capacity(s.len() + 16);
        let mut rest = s.as_str();
        while let Some(pos) = rest.find('`') {
            if let Some(end) = rest[pos + 1..].find('`') {
                out.push_str(&rest[..pos]);
                out.push_str("<code>");
                out.push_str(&rest[pos + 1..pos + 1 + end]);
                out.push_str("</code>");
                rest = &rest[pos + 2 + end..];
            } else {
                out.push_str(rest);
                rest = "";
            }
        }
        out.push_str(rest);

        let mut out2 = String::with_capacity(out.len() + 16);
        let mut rest = out.as_str();
        while let Some(pos) = rest.find("**") {
            if let Some(end) = rest[pos + 2..].find("**") {
                out2.push_str(&rest[..pos]);
                out2.push_str("<strong>");
                out2.push_str(&rest[pos + 2..pos + 2 + end]);
                out2.push_str("</strong>");
                rest = &rest[pos + 4 + end..];
            } else {
                out2.push_str(rest);
                rest = "";
            }
        }
        out2.push_str(rest);

        let mut out3 = String::with_capacity(out2.len() + 16);
        let mut rest = out2.as_str();
        while let Some(pos) = rest.find('*') {
            if let Some(end) = rest[pos + 1..].find('*') {
                out3.push_str(&rest[..pos]);
                out3.push_str("<em>");
                out3.push_str(&rest[pos + 1..pos + 1 + end]);
                out3.push_str("</em>");
                rest = &rest[pos + 2 + end..];
            } else {
                out3.push_str(rest);
                rest = "";
            }
        }
        out3.push_str(rest);

        let mut out4 = String::with_capacity(out3.len() + 16);
        let mut rest = out3.as_str();
        while let Some(pos) = rest.find('[') {
            let after = &rest[pos + 1..];
            if let Some(mid) = after.find("](") {
                let tail = &after[mid + 2..];
                if let Some(end) = tail.find(')') {
                    let text = &after[..mid];
                    let url = &tail[..end];
                    out4.push_str(&rest[..pos]);
                    // 3.16: '/' đơn = nội bộ, nhưng '//' = protocol-relative
                    // sang host ngoài — chặn như markdown.rs và doc.js.
                    let safe = (url.starts_with("http://")
                        || url.starts_with("https://")
                        || (url.starts_with('/') && !url.starts_with("//")))
                        && !url.contains('"');
                    if safe {
                        out4.push_str(&format!("<a href=\"{url}\" rel=\"noopener\">{text}</a>"));
                    } else {
                        out4.push_str(&format!("[{text}]({url})"));
                    }
                    rest = &tail[end + 1..];
                    continue;
                }
            }
            out4.push_str(&rest[..pos + 1]);
            rest = after;
        }
        out4.push_str(rest);
        out4
    };

    let mut html = String::with_capacity(src.len() + 64);
    let mut para: Vec<String> = vec![];
    let mut in_list = false;

    macro_rules! flush_para {
        () => {
            if !para.is_empty() {
                if !in_list {
                    html.push_str("<p>");
                    html.push_str(&para.join("<br>"));
                    html.push_str("</p>");
                }
                para.clear();
            }
        };
    }

    for raw in src.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if in_list {
                html.push_str("</ul>");
                in_list = false;
            }
            flush_para!();
            continue;
        }
        if let Some(text) = line.strip_prefix("### ") {
            if in_list {
                html.push_str("</ul>");
                in_list = false;
            }
            flush_para!();
            html.push_str(&format!("<h3>{}</h3>", inline(text)));
        } else if let Some(text) = line.strip_prefix("## ") {
            if in_list {
                html.push_str("</ul>");
                in_list = false;
            }
            flush_para!();
            html.push_str(&format!("<h2>{}</h2>", inline(text)));
        } else if let Some(text) = line.strip_prefix("# ") {
            if in_list {
                html.push_str("</ul>");
                in_list = false;
            }
            flush_para!();
            html.push_str(&format!("<h1>{}</h1>", inline(text)));
        } else if let Some(text) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            if !in_list {
                flush_para!();
                html.push_str("<ul>");
                in_list = true;
            }
            html.push_str(&format!("<li>{}</li>", inline(text)));
        } else {
            if in_list {
                html.push_str("</ul>");
                in_list = false;
            }
            para.push(inline(line));
        }
    }
    if in_list {
        html.push_str("</ul>");
    }
    flush_para!();
    html
}

// ---------- Notes: trang & thao tác ----------

#[derive(Deserialize)]
pub struct NotesQuery {
    pub q: Option<String>,
    pub tag: Option<String>,
    pub err: Option<String>,
    pub ok: Option<String>,
    pub shared: Option<String>,
}

pub async fn notes_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<NotesQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let owner = current.user.id;
    let rows = apps::list_notes(&state.pool, owner, q.q.as_deref(), q.tag.as_deref()).await?;
    let trashed = apps::purged_notes_list(&state.pool, owner).await?;
    let note_view = |n: &apps::NoteRow, snip: usize| NoteView {
        id: n.id.to_string(),
        title: n.title.clone(),
        body: n.body.clone(),
        snippet: n
            .body
            .chars()
            .take(snip)
            .collect::<String>()
            .replace('\n', " "),
        tags: n.tags.clone(),
        pinned: n.pinned,
        updated: n.updated_at.format("%d/%m/%Y %H:%M").to_string(),
    };
    Ok(HtmlTemplate(NotesPageTemplate {
        user: user_view(&current),
        notes: rows.iter().map(|n| note_view(n, 160)).collect(),
        trashed: trashed.iter().map(|n| note_view(n, 80)).collect(),
        query: q.q.clone().unwrap_or_default(),
        tag: q.tag.clone().unwrap_or_default(),
        error: q.err.clone().unwrap_or_default(),
        ok: q.ok.clone().unwrap_or_default(),
        share_link: q.shared.clone(),
    })
    .into_response())
}

#[derive(Deserialize)]
pub struct NoteForm {
    pub title: String,
    pub body: String,
    pub tags: String,
    #[serde(default)]
    pub pinned: Option<String>,
}

pub async fn note_create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<NoteForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let ip = current.ip.clone();
    match apps::create_note(
        &state.pool,
        current.user.id,
        &form.title,
        &form.body,
        apps::parse_tags(&form.tags),
        form.pinned.as_deref() == Some("1"),
        ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to("/app/notes?ok=created").into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

pub async fn note_update_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<NoteForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let ip = current.ip.clone();
    match apps::update_note(
        &state.pool,
        current.user.id,
        id,
        &form.title,
        &form.body,
        apps::parse_tags(&form.tags),
        form.pinned.as_deref() == Some("1"),
        ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to("/app/notes?ok=saved").into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

pub async fn note_trash_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::trash_note(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/notes?ok=trashed").into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

pub async fn note_restore_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::restore_note(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/notes?ok=restored").into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

#[derive(Deserialize)]
pub struct ShareDaysForm {
    pub days: Option<String>,
}

pub async fn note_share_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<ShareDaysForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    let days = form.days.as_deref().and_then(|d| d.parse::<i64>().ok());
    match apps::share_note(
        &state.pool,
        current.user.id,
        id,
        days,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(token) => Ok(Redirect::to(&format!("/app/notes?shared=/n/{token}")).into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

pub async fn note_unshare_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::revoke_note_share(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/notes?ok=unshared").into_response()),
        Err(e) => Ok(back_with("/app/notes?", "err", &e)),
    }
}

/// Trang công khai của ghi chú chia sẻ — không cần đăng nhập.
pub async fn note_share_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    let Some(note) = apps::resolve_note_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    Ok((
        StatusCode::OK,
        HtmlTemplate(NoteSharePublicTemplate {
            title: note.title.clone(),
            rendered: render_markdown(&note.body),
            tags: note.tags.clone(),
            updated: note.updated_at.format("%d/%m/%Y %H:%M").to_string(),
        }),
    )
        .into_response())
}

// ---------- Calendar ----------

#[derive(Deserialize)]
pub struct CalendarQuery {
    pub m: Option<String>, // YYYY-MM
    pub err: Option<String>,
    pub ok: Option<String>,
}

#[derive(Deserialize)]
pub struct EventForm {
    pub title: String,
    pub body: String,
    pub location: String,
    pub date: String,  // YYYY-MM-DD
    pub start: String, // HH:MM
    pub end: String,   // HH:MM
    #[serde(default)]
    pub all_day: Option<String>,
    pub rrule: String,
}

fn month_bound(year: i32, month: u32) -> Option<(chrono::DateTime<Utc>, chrono::DateTime<Utc>)> {
    let first = Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single()?;
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next = Utc.with_ymd_and_hms(ny, nm, 1, 0, 0, 0).single()?;
    Some((first, next - Duration::seconds(1)))
}

fn month_name_vi(m: u32) -> &'static str {
    match m {
        1 => "Tháng một",
        2 => "Tháng hai",
        3 => "Tháng ba",
        4 => "Tháng tư",
        5 => "Tháng năm",
        6 => "Tháng sáu",
        7 => "Tháng bảy",
        8 => "Tháng tám",
        9 => "Tháng chín",
        10 => "Tháng mười",
        11 => "Tháng mười một",
        _ => "Tháng mười hai",
    }
}

fn rrule_label_vi(r: &str) -> &'static str {
    match r {
        "DAILY" => "Lặp lại mỗi ngày",
        "WEEKLY" => "Lặp lại mỗi tuần",
        "MONTHLY" => "Lặp lại mỗi tháng",
        _ => "Không lặp lại",
    }
}

pub async fn calendar_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<CalendarQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let today = Utc::now();
    let (year, month) = match q.m.as_deref().and_then(|m| m.split_once('-')) {
        Some((y, mo)) => (
            y.parse::<i32>().unwrap_or(today.year()),
            mo.parse::<u32>().unwrap_or(today.month()).clamp(1, 12),
        ),
        None => (today.year(), today.month()),
    };
    let Some((from, to)) = month_bound(year, month) else {
        return Ok(status_page(
            &current,
            "Tháng không hợp lệ",
            "Không dựng được lịch của tháng này.",
            "/app/calendar",
        ));
    };
    let events = apps::list_events_in(&state.pool, current.user.id, from, to).await?;

    // Lưới 6 tuần bắt đầu từ thứ Hai của tuần chứa ngày 1.
    let Some(first) = Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single() else {
        return Ok(status_page(
            &current,
            "Tháng không hợp lệ",
            "Ngày 1 không dựng được.",
            "/app/calendar",
        ));
    };
    let leading = first.weekday().num_days_from_monday() as i64;
    let grid_start = first - Duration::days(leading);

    // V2-56: ô đầu tháng (tháng xám) cần sự kiện THÁNG TRƯỚC cuối tháng —
    // list_events_in chỉ lấy từ ngày 1 nên các ô đó luôn trống. Kéo thêm
    // khoảng `leading` ngày về trước.
    let lead_events = if leading > 0 {
        apps::list_events_in(
            &state.pool,
            current.user.id,
            grid_start,
            first - Duration::seconds(1),
        )
        .await
        .unwrap_or_default()
    } else {
        vec![]
    };

    // Sự kiện theo ngày (khóa là ngày tuyệt đối để không lẫn tháng xám).
    let mut day_events: HashMap<(i32, u32, u32), Vec<crate::templates::CalEventView>> =
        HashMap::new();
    for (e, occ) in lead_events.iter().chain(&events) {
        for (s, t) in occ {
            day_events
                .entry((s.year(), s.month(), s.day()))
                .or_default()
                .push(crate::templates::CalEventView {
                    title: e.title.clone(),
                    time: if e.all_day {
                        "cả ngày".to_owned()
                    } else {
                        // V2-60: hiển thị giờ địa phương (múi giờ cấu hình),
                        // không còn in giờ UTC thô không nhãn.
                        let tz = state.config.tz();
                        format!(
                            "{}–{}",
                            s.with_timezone(&tz).format("%H:%M"),
                            t.with_timezone(&tz).format("%H:%M")
                        )
                    },
                    location: e.location.clone(),
                });
        }
    }

    let mut weeks: Vec<Vec<crate::templates::CalDayView>> = vec![];
    for w in 0..6 {
        let mut row = vec![];
        for d in 0..7 {
            let day = grid_start + Duration::days(w * 7 + d);
            row.push(crate::templates::CalDayView {
                day: day.day(),
                in_month: day.month() == month,
                is_today: day.date_naive() == today.date_naive(),
                events: day_events
                    .remove(&(day.year(), day.month(), day.day()))
                    .unwrap_or_default(),
            });
        }
        weeks.push(row);
    }
    let prev = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    let next = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    Ok(HtmlTemplate(CalendarPageTemplate {
        user: user_view(&current),
        year,
        month_name: month_name_vi(month),
        weeks,
        prev: format!("?m={}-{:02}", prev.0, prev.1),
        next: format!("?m={}-{:02}", next.0, next.1),
        this_month: format!("{}-{:02}", today.year(), today.month()),
        error: q.err.clone().unwrap_or_default(),
        ok: q.ok.clone().unwrap_or_default(),
    })
    .into_response())
}

pub async fn event_create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<EventForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let all_day = form.all_day.as_deref() == Some("1");
    let date = chrono::NaiveDate::parse_from_str(&form.date, "%Y-%m-%d")
        .map_err(|_| AppError(anyhow::anyhow!("ngày không hợp lệ")))?;
    // V2-60: giờ form là giờ ĐỊA PHƯƠNG của người dùng — chuyển sang UTC
    // bằng múi giờ cấu hình (trước đây gán thẳng .and_utc() lệch +7 tiếng).
    let tz = state.config.tz();
    let (starts, ends) = if all_day {
        // Sự kiện cả ngày giữ mốc nửa đêm GIỜ ĐỊA PHƯƠNG, hiển thị lại đúng ngày.
        let s = date
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(tz)
            .earliest()
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .unwrap_or_else(|| date.and_hms_opt(0, 0, 0).unwrap().and_utc());
        // V2-82: chuẩn hoá hai đường về cùng ranh giới 23:59:59 địa phương
        // (iCal trước đây +23h tính 23:00 lẻ).
        let e = date
            .and_hms_opt(23, 59, 59)
            .unwrap()
            .and_local_timezone(tz)
            .earliest()
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .unwrap_or_else(|| date.and_hms_opt(23, 59, 59).unwrap().and_utc());
        (s, e)
    } else {
        let s = chrono::NaiveDateTime::parse_from_str(
            &format!("{} {}", form.date, form.start),
            "%Y-%m-%d %H:%M",
        )
        .map_err(|_| AppError(anyhow::anyhow!("thời gian bắt đầu không hợp lệ")))?;
        let s_local = s
            .and_local_timezone(tz)
            .earliest()
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .unwrap_or_else(|| s.and_utc());
        let e = chrono::NaiveDateTime::parse_from_str(
            &format!("{} {}", form.date, form.end),
            "%Y-%m-%d %H:%M",
        )
        .map(|t| {
            t.and_local_timezone(tz)
                .earliest()
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .unwrap_or_else(|| t.and_utc())
        })
        .unwrap_or_else(|_| s_local + Duration::hours(1));
        (s_local, e)
    };
    let back = format!("/app/calendar?m={}", &form.date[..7.min(form.date.len())]);
    match apps::create_event(
        &state.pool,
        current.user.id,
        &form.title,
        &form.body,
        &form.location,
        starts,
        ends,
        all_day,
        &form.rrule,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to(&format!("{back}&ok=created")).into_response()),
        Err(e) => Ok(back_with(&back, "err", &e)),
    }
}

pub async fn event_trash_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::trash_event(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/calendar?ok=trashed").into_response()),
        Err(e) => Ok(back_with("/app/calendar?", "err", &e)),
    }
}

pub async fn event_share_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<ShareDaysForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    let days = form.days.as_deref().and_then(|d| d.parse::<i64>().ok());
    match apps::share_event(
        &state.pool,
        current.user.id,
        id,
        days,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(token) => Ok(Redirect::to(&format!("/app/calendar?shared=/e/{token}")).into_response()),
        Err(e) => Ok(back_with("/app/calendar?", "err", &e)),
    }
}

pub async fn event_unshare_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::revoke_event_share(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/calendar?ok=unshared").into_response()),
        Err(e) => Ok(back_with("/app/calendar?", "err", &e)),
    }
}

/// Trang công khai của sự kiện (khách mời mở link, chỉ đọc).
pub async fn event_share_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    let Some(e) = apps::resolve_event_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    Ok((
        StatusCode::OK,
        HtmlTemplate(EventSharePublicTemplate {
            title: e.title.clone(),
            body: e.body.clone(),
            location: e.location.clone(),
            when: if e.all_day {
                format!("{} · cả ngày", e.starts_at.format("%d/%m/%Y"))
            } else {
                format!(
                    "{} {}–{}",
                    e.starts_at.format("%d/%m/%Y"),
                    e.starts_at.format("%H:%M"),
                    e.ends_at.format("%H:%M")
                )
            },
            rrule_label: rrule_label_vi(&e.rrule),
        }),
    )
        .into_response())
}

/// Xuất toàn bộ sự kiện (± vài năm quanh hiện tại) của người dùng ra iCal.
pub async fn calendar_export(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let now = Utc::now();
    let from = Utc
        .with_ymd_and_hms(now.year() - 1, 1, 1, 0, 0, 0)
        .single()
        .unwrap_or(now);
    let to = Utc
        .with_ymd_and_hms(now.year() + 2, 1, 1, 0, 0, 0)
        .single()
        .unwrap_or(now);
    let events = apps::list_events_in(&state.pool, current.user.id, from, to).await?;
    let rows: Vec<apps::EventRow> = events.iter().map(|(e, _)| e.clone()).collect();
    let body = apps::export_ical(&rows);
    Ok((
        [
            (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"zentbase-calendar.ics\"",
            ),
        ],
        body,
    )
        .into_response())
}

/// Nhập iCal qua upload (multipart); giới hạn 20 MB. Parse chạy blocking.
pub async fn calendar_import(
    State(state): State<AppState>,
    current: CurrentUser,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let mut content: Option<Vec<u8>> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e.to_string())))?
    {
        if field.name() == Some("file") {
            let mut buf: Vec<u8> = vec![];
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|e| AppError(anyhow::anyhow!(e.to_string())))?
            {
                buf.extend_from_slice(&chunk);
                if buf.len() > 20 * 1024 * 1024 {
                    return Ok(status_page(
                        &current,
                        "Tệp quá lớn",
                        "Tệp iCal giới hạn 20 MB.",
                        "/app/calendar",
                    ));
                }
            }
            content = Some(buf);
        }
    }
    let Some(bytes) = content else {
        return Ok(status_page(
            &current,
            "Thiếu tệp",
            "Chưa chọn tệp .ics để nhập.",
            "/app/calendar",
        ));
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let pool = state.pool.clone();
    let owner = current.user.id;
    let ip = current.ip.clone();
    let ip2 = ip.clone();
    // Parse thuần chạy blocking; phần DB đợi xong rồi mới chạy trên runtime.
    let parsed = tokio::task::spawn_blocking(move || apps::parse_ical(&text))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e.to_string())))?;
    let report = apps::import_ical_parsed(&pool, owner, parsed, ip2.as_deref())
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let msg = format!(
        "Đã nhập {} sự kiện, bỏ qua {}.{}",
        report.created,
        report.skipped + report.errors.len(),
        if report.errors.is_empty() {
            String::new()
        } else {
            format!(" Lỗi: {}", report.errors.join("; "))
        }
    );
    Ok(status_page(
        &current,
        "Nhập iCal xong",
        &msg,
        "/app/calendar",
    ))
}

// ---------- Photos ----------

#[derive(Deserialize)]
pub struct PhotosQuery {
    pub err: Option<String>,
    pub ok: Option<String>,
    pub shared: Option<String>,
    /// V2-64: số ảnh mỗi trang (60 mặc định, trần 5000).
    pub limit: Option<String>,
}

fn photo_item(f: &files::FileRow) -> PhotoItem {
    PhotoItem {
        id: f.id.to_string(),
        name: f.name.clone(),
    }
}

pub async fn photos_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<PhotosQuery>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let owner = current.user.id;
    // V2-64: trang mặc định 60 ảnh, ?limit=tới 5000 — ảnh cũ vẫn xem và gom
    // vào album được thay vì bị cắt cứng 500.
    let limit = q
        .limit
        .and_then(|v| v.parse::<i64>().ok())
        .map(|v| v.clamp(60, 5000))
        .unwrap_or(60);
    let photos = apps::library_photos_limited(&state.pool, owner, limit).await?;
    let albums = apps::list_albums(&state.pool, owner).await?;
    let trashed_albums = apps::list_trashed_albums(&state.pool, owner).await?;
    let mut album_views: Vec<AlbumView> = vec![];
    for a in &albums {
        let count = sqlx::query_scalar::<_, i64>(
            "select count(*) from photo_album_files af
             join photo_albums a2 on a2.id = af.album_id
             join files f on f.id = af.file_id
             where af.album_id = $1 and a2.owner_id = $2 and f.deleted_at is null",
        )
        .bind(a.id)
        .bind(owner)
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
        album_views.push(AlbumView {
            id: a.id.to_string(),
            name: a.name.clone(),
            count,
            updated: a.updated_at.format("%d/%m/%Y").to_string(),
        });
    }
    Ok(HtmlTemplate(PhotosPageTemplate {
        user: user_view(&current),
        photos: photos.iter().map(photo_item).collect(),
        albums: album_views,
        trashed_albums: trashed_albums
            .iter()
            .map(|a| AlbumView {
                id: a.id.to_string(),
                name: a.name.clone(),
                count: 0,
                updated: a.updated_at.format("%d/%m/%Y").to_string(),
            })
            .collect(),
        error: q.err.clone().unwrap_or_default(),
        ok: q.ok.clone().unwrap_or_default(),
        share_link: q.shared.clone(),
        more_url: if photos.len() as i64 >= limit && limit < 5000 {
            format!("/app/photos?limit={}", (limit * 4).min(5000))
        } else {
            String::new()
        },
    })
    .into_response())
}

#[derive(Deserialize)]
pub struct AlbumForm {
    pub name: String,
}

pub async fn album_create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<AlbumForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::create_album(
        &state.pool,
        current.user.id,
        &form.name,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to("/app/photos?ok=album").into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

pub async fn album_rename_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<AlbumForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::rename_album(
        &state.pool,
        current.user.id,
        id,
        &form.name,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to("/app/photos?ok=renamed").into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

pub async fn album_trash_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::trash_album(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/photos?ok=album-trashed").into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

/// V2-58: khôi phục album từ thùng rác — form xoá có cảnh báo riêng đã có.
pub async fn album_restore_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::restore_album(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/photos?ok=album-restored").into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

#[derive(Deserialize)]
pub struct AlbumPhotoForm {
    pub file_id: Uuid,
    #[serde(default)]
    pub remove: Option<String>,
}

/// Thêm / bỏ ảnh vào album từ trang album.
pub async fn album_photo_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<AlbumPhotoForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let add = form.remove.is_none();
    match apps::album_toggle_photo(
        &state.pool,
        current.user.id,
        id,
        form.file_id,
        add,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(_) => Ok(Redirect::to(&format!(
            "/app/photos?ok=photo-{}",
            if add { "added" } else { "removed" }
        ))
        .into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

/// Trang chi tiết album: lưới ảnh + form gom ảnh từ thư viện.
pub async fn album_detail_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(crate::authz::forbidden_page());
    }
    let owner = current.user.id;
    let albums = apps::list_albums(&state.pool, owner).await?;
    let Some(album) = albums.iter().find(|a| a.id == id) else {
        return Ok(not_found_page());
    };
    let in_album = apps::album_photos(&state.pool, owner, id).await?;
    let library = apps::library_photos(&state.pool, owner).await?;
    let in_ids: Vec<Uuid> = in_album.iter().map(|f| f.id).collect();
    let candidates: Vec<PhotoItem> = library
        .iter()
        .filter(|f| !in_ids.contains(&f.id))
        .map(photo_item)
        .collect();
    Ok(HtmlTemplate(crate::templates::AlbumDetailTemplate {
        user: user_view(&current),
        id: album.id.to_string(),
        name: album.name.clone(),
        photos: in_album.iter().map(photo_item).collect(),
        candidates,
    })
    .into_response())
}

pub async fn album_share_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<ShareDaysForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    let days = form.days.as_deref().and_then(|d| d.parse::<i64>().ok());
    match apps::share_album(
        &state.pool,
        current.user.id,
        id,
        days,
        current.ip.as_deref(),
    )
    .await
    {
        Ok(token) => Ok(Redirect::to(&format!("/app/photos?shared=/a/{token}")).into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

pub async fn album_unshare_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(crate::authz::forbidden_page());
    }
    match apps::revoke_album_share(&state.pool, current.user.id, id, current.ip.as_deref()).await {
        Ok(_) => Ok(Redirect::to("/app/photos?ok=unshared").into_response()),
        Err(e) => Ok(back_with("/app/photos?", "err", &e)),
    }
}

/// Trang công khai của album (chỉ đọc): lưới thumbnail, không nút sửa.
pub async fn album_share_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    let Some(album) = apps::resolve_album_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    let rows = sqlx::query_as::<_, files::FileRow>(
        "select f.id, f.folder_id, f.name, f.owner_id, f.current_version, f.size, f.checksum,
                f.content_type, f.deleted_at, f.deleted_by, f.created_at, f.updated_at,
                f.e2ee_space, f.e2ee_name_enc
         from photo_album_files af
         join files f on f.id = af.file_id
         where af.album_id = $1 and f.deleted_at is null and f.e2ee_space is null
         order by af.added_at desc limit 500",
    )
    .bind(album.id)
    .fetch_all(&state.pool)
    .await?;
    Ok((
        StatusCode::OK,
        HtmlTemplate(AlbumPublicTemplate {
            name: album.name.clone(),
            token,
            photos: rows.iter().map(photo_item).collect(),
        }),
    )
        .into_response())
}

// ---------- worker quét ảnh ----------

/// Một vòng quét: tối đa 200 tệp để không làm nghẽn DB.
pub async fn photo_scan_once(state: &AppState) -> usize {
    let candidates = match apps::photos_to_index(&state.pool, 200).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(?e, "lỗi quét ảnh");
            return 0;
        }
    };
    let store = state.files.clone();
    let mut indexed = 0;
    for f in candidates {
        // Thumbnail đã có từ pipeline G5; ảnh cũ trước G9 thì sinh tại chỗ.
        let key = files::thumb_key(&f.checksum);
        if !store.exists(&key).await {
            if let Ok(bytes) = store.get(&files::blob_key(&f.checksum)).await {
                if let Ok(Some(thumb)) =
                    tokio::task::spawn_blocking(move || files::make_thumbnail(&bytes)).await
                {
                    let _ = store.put(&key, thumb).await;
                }
            }
        }
        if let Ok(n) = apps::index_photo(&state.pool, f.id, f.owner_id).await {
            indexed += n as usize;
        }
    }
    indexed
}

/// Vòng lặp quét nền: 30 giây một vòng — đủ nhanh cho tiêu chí "trong một phút".
pub async fn photo_scan_loop(state: AppState) {
    loop {
        let n = photo_scan_once(&state).await;
        if n > 0 {
            tracing::info!(n, "photo worker đã lập chỉ mục ảnh mới");
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_headers_lists_and_inline() {
        let md = "# Tiêu đề\nđoạn **đậm** và *nghiêng* với `code`\n\n- mục một\n- mục hai\n\n[link](https://x.example) và [x](javascript:alert(1))";
        let html = render_markdown(md);
        assert!(html.contains("<h1>Tiêu đề</h1>"));
        assert!(html.contains("<strong>đậm</strong>"));
        assert!(html.contains("<em>nghiêng</em>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<ul><li>mục một</li><li>mục hai</li></ul>"));
        assert!(html.contains("<a href=\"https://x.example\" rel=\"noopener\">link</a>"));
        assert!(!html.contains("href=\"javascript:"));
    }

    #[test]
    fn markdown_escapes_html_input() {
        let html = render_markdown("<script>alert(1)</script> & <b>x</b>");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("&amp;"));
    }

    #[test]
    fn month_bounds_are_correct() {
        let (from, to) = month_bound(2026, 12).unwrap();
        assert_eq!(from.format("%Y-%m-%d").to_string(), "2026-12-01");
        assert!(to.format("%Y-%m-%d").to_string().starts_with("2026-12-31"));
        let (from, _) = month_bound(2026, 2).unwrap();
        assert_eq!(from.format("%Y-%m-%d").to_string(), "2026-02-01");
    }
}
