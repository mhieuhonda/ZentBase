//! G10 — trang tìm kiếm toàn cục: một ô tìm trên thanh ứng dụng, một trang
//! kết quả gom theo loại tài nguyên (bản ghi, tệp, ghi chú, sự kiện).

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::authz::{self, CurrentUser};
use crate::error::AppError;
use crate::search;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, SearchPageTemplate, UserView};

#[derive(Deserialize)]
pub struct SearchPageQuery {
    pub q: Option<String>,
}

pub async fn search_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<SearchPageQuery>,
) -> Result<Response, AppError> {
    let query = q.q.unwrap_or_default().trim().to_owned();
    let results = search::global_search(
        &state.pool,
        &state.meta,
        current.user.id,
        current.can(authz::FILE_MANAGE),
        current.can(authz::BASE_ADMIN),
        &query,
    )
    .await?;
    Ok(HtmlTemplate(SearchPageTemplate {
        user: user_view(&current),
        query,
        total: results.total(),
        bases: results.bases,
        tables: results.tables,
        records: results.records,
        files: results.files,
        notes: results.notes,
        events: results.events,
    })
    .into_response())
}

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
        can_manage_members: current.can(crate::authz::MEMBER_MANAGE),
        can_read_audit: current.can(crate::authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}
