pub mod ids;
pub mod outrounds;
pub mod snapshot;

use std::collections::{HashMap, HashSet};

use axum::{
    Extension, Form,
    extract::{Path, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
};
use chrono::NaiveDateTime;
use minijinja::context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::MySqlConnection;

use crate::{
    App,
    auth::access,
    auth::legacy_session::Actor,
    auth::login,
    board::outrounds as board_outrounds,
    board::snapshot::{self as board_snapshot, Pairings},
    private,
    render::html::{self, Navigation},
    render::legacy_html,
    staff::roster_notice as staff_roster_notice,
    unavailable,
};

pub enum BoardError {
    Closed,
    Denied,
    Conflict(&'static str),
    Missing,
    Storage,
}

impl From<sqlx::Error> for BoardError {
    fn from(error: sqlx::Error) -> Self {
        crate::http::support::log_internal_error("board", &error);
        Self::Storage
    }
}

pub fn respond_error(actor: Actor, error: BoardError, back: &'static str) -> Response {
    match error {
        BoardError::Storage => unavailable(),
        BoardError::Missing => private((StatusCode::NOT_FOUND, "Item not found.")),
        BoardError::Denied => access::access_denied(),
        BoardError::Closed => private((StatusCode::FORBIDDEN, "Board access is unavailable.")),
        BoardError::Conflict(message) => html::render(
            "error.html",
            context! {
                title => "Change unavailable", heading => message, back, nav => Navigation::new(actor, true),
            },
            StatusCode::CONFLICT,
        ),
    }
}

pub fn csrf_valid(headers: &HeaderMap, token: &str) -> bool {
    login::valid_csrf(headers, token)
}

pub fn csrf_error() -> Response {
    crate::http::support::csrf_failed()
}

pub async fn lock_board(
    db: &mut MySqlConnection,
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
) -> Result<i32, BoardError> {
    crate::db::locks::lock_tournament_gate(db).await?;
    // The session, account, group or tournament phase can change while queued.
    match access::current_board(db, app, actor, headers).await {
        Ok(Actor::User {
            id, board: true, ..
        }) => Ok(id),
        Err(
            access::PortalAccessError::Database
            | access::PortalAccessError::Session(crate::auth::legacy_session::SessionError::Database),
        ) => Err(BoardError::Storage),
        Err(access::PortalAccessError::Denied) => Err(BoardError::Denied),
        _ => Err(BoardError::Closed),
    }
}

pub async fn home(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    const PATH: &str = "/apda-board/";
    let Ok(csrf) = login::TemplateCsrf::new(&headers) else {
        return unavailable();
    };
    let Ok(mut db) = app.db.begin().await else {
        return unavailable();
    };
    let actor = match access::current_board(&mut db, &app, actor, &headers).await {
        Ok(actor) => actor,
        Err(error) => {
            drop(db);
            return error.response(&app, &headers).await;
        }
    };
    let result = async {
        let schools = crate::board::ids::list(&mut db, crate::board::ids::Kind::School).await?;
        let debaters = crate::board::ids::list(&mut db, crate::board::ids::Kind::Debater).await?;
        let schools_missing_apda_ids: Vec<_> = schools
            .iter()
            .filter(|row| row.missing())
            .map(|row| row.id)
            .collect();
        let debaters_missing_apda_ids: Vec<_> = debaters
            .iter()
            .filter(|row| row.missing())
            .map(|row| row.id)
            .collect();
        let school_list: Vec<_> = schools.iter().map(|row| (row.id, &row.name)).collect();
        let debater_list: Vec<_> = debaters.iter().map(|row| (row.id, &row.name)).collect();
        let shell = legacy_html::shell(&mut db, actor, PATH).await?;
        db.commit().await?;
        let mut response = staff_roster_notice::render(
            &app,
            &headers,
            PATH,
            "apda_board/home.html",
            shell,
            context! {
                csrf_input => csrf.input(), school_list, debater_list,
                schools_missing_apda_count => schools_missing_apda_ids.len(),
                debaters_missing_apda_count => debaters_missing_apda_ids.len(),
                schools_missing_apda_ids, debaters_missing_apda_ids,
            },
            StatusCode::OK,
        );
        csrf.set_cookie(&mut response, &headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

pub async fn inrounds(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    inround_page(&app, actor, &headers, &uri, None).await
}

pub async fn inround(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    uri: Uri,
    Path(round): Path<i32>,
) -> Response {
    inround_page(&app, actor, &headers, &uri, Some(round)).await
}

async fn inround_page(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    uri: &Uri,
    selected: Option<i32>,
) -> Response {
    let Ok(mut db) = app.db.begin().await else {
        return unavailable();
    };
    let actor = match access::refreshed_user(&mut db, app, actor, headers).await {
        Ok(actor) => actor,
        Err(error) => {
            drop(db);
            return error.response(app, headers).await;
        }
    };
    if let Err(error) = access::require_open_board(&mut db, actor).await {
        drop(db);
        return error.response(app, headers).await;
    }
    let result = async {
        let shell = legacy_html::shell(&mut db, actor, uri.path()).await?;
        if selected.is_some_and(|round| round < 0) {
            db.commit().await?;
            return Ok(legacy_html::render(
                "common/404.html",
                shell,
                context! {},
                StatusCode::NOT_FOUND,
            ));
        }
        let history = board_snapshot::histories(&mut db, "round").await?;
        let manual_only = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .filter_map(|(key, value)| (key == "manual").then_some(value))
            .last()
            .is_some_and(|value| value == "1");
        let live = sqlx::query_as::<_, (i32, i32)>(
            "SELECT id, round_number FROM tab_round ORDER BY round_number, id",
        )
        .fetch_all(&mut *db)
        .await?;
        let live_ids: HashSet<_> = live.iter().map(|&(id, _)| id).collect();
        let mut round_numbers: Vec<_> = live
            .into_iter()
            .filter_map(|(id, number)| {
                (!manual_only || history.retained.contains_key(&id)).then_some(number)
            })
            .collect();
        if manual_only {
            round_numbers.extend(
                history
                    .removed
                    .iter()
                    .filter_map(|(_, snapshot)| snapshot.round_number),
            );
            round_numbers.sort_unstable();
        }
        round_numbers.dedup();
        let round_number = selected
            .filter(|round| !manual_only || round_numbers.contains(round))
            .or_else(|| round_numbers.last().copied());
        let rows = if let Some(round) = round_number {
            board_snapshot::capture(&mut db, Pairings::Inround(round)).await?
        } else {
            Default::default()
        };
        db.commit().await?;
        let deleted: Vec<_> = history
            .removed
            .iter()
            .filter(|(id, snapshot)| {
                round_number.is_some()
                    && snapshot.round_number == round_number
                    && !live_ids.contains(id)
            })
            .map(|(id, snapshot)| board_outrounds::deleted_pairing(*id, snapshot, &history))
            .collect();
        let pairings: Vec<_> = rows
            .iter()
            .filter(|(id, _)| !manual_only || history.retained.contains_key(id))
            .map(|(&id, snapshot)| board_outrounds::pairing(id, snapshot, &history))
            .collect();
        Ok::<_, sqlx::Error>(legacy_html::render(
            "apda_board/inrounds.html",
            shell,
            context! { pairings, deleted, round_number, round_numbers, manual_only },
            StatusCode::OK,
        ))
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

#[derive(Serialize)]
struct Judge<'a> {
    id: i32,
    name: String,
    is_dino: bool,
    history: Option<&'a Vec<DinoChange>>,
}

#[derive(Serialize)]
struct DinoChange {
    actor: String,
    time: String,
    before: bool,
    after: bool,
}

const JUDGES: &str = "/apda-board/judges/";

pub async fn judges(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let Ok(csrf) = login::TemplateCsrf::new(&headers) else {
        return unavailable();
    };
    let Ok(mut db) = app.db.begin().await else {
        return unavailable();
    };
    let actor = match access::refreshed_user(&mut db, &app, actor, &headers).await {
        Ok(actor) => actor,
        Err(error) => {
            drop(db);
            return error.response(&app, &headers).await;
        }
    };
    if let Err(error) = access::require_open_board(&mut db, actor).await {
        drop(db);
        return error.response(&app, &headers).await;
    }
    let result = async {
        let mut history: HashMap<i32, Vec<DinoChange>> = HashMap::new();
        for (id, actor, time, before, after) in
            sqlx::query_as::<_, (i32, String, NaiveDateTime, String, String)>(
                "SELECT CAST(a.object_id AS SIGNED), COALESCE(u.username, 'Unknown'), a.created_at,
                    JSON_UNQUOTE(JSON_EXTRACT(a.changes, '$.is_dino.before')),
                    JSON_UNQUOTE(JSON_EXTRACT(a.changes, '$.is_dino.after'))
             FROM tab_auditevent a JOIN django_content_type t ON t.id = a.content_type_id
             LEFT JOIN auth_user u ON u.id = a.user_id
             WHERE t.app_label = 'tab' AND t.model = 'judge'
                 AND JSON_TYPE(JSON_EXTRACT(a.changes, '$.is_dino.before')) = 'BOOLEAN'
                 AND JSON_TYPE(JSON_EXTRACT(a.changes, '$.is_dino.after')) = 'BOOLEAN'
             ORDER BY a.created_at DESC, a.id DESC",
            )
            .fetch_all(&mut *db)
            .await?
        {
            history.entry(id).or_default().push(DinoChange {
                actor,
                time: time.format("%Y-%m-%dT%H:%M:%S").to_string(),
                before: before == "true",
                after: after == "true",
            });
        }
        let judges: Vec<_> = sqlx::query_as::<_, (i32, String, bool)>(
            "SELECT id, name, is_dino FROM tab_judge ORDER BY name, id",
        )
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .map(|(id, name, is_dino)| Judge {
            id,
            name,
            is_dino,
            history: history.get(&id),
        })
        .collect();
        let shell = legacy_html::shell(&mut db, actor, JUDGES).await?;
        db.commit().await?;
        let mut response = legacy_html::render(
            "apda_board/judges.html",
            shell,
            context! { judges, csrf_input => csrf.input() },
            StatusCode::OK,
        );
        csrf.set_cookie(&mut response, &headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeForm {
    csrfmiddlewaretoken: String,
    judge: i32,
    is_dino: Option<String>,
}

pub async fn update_judge(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    form: Result<Form<JudgeForm>, FormRejection>,
) -> Response {
    let Ok(Form(form)) = form else {
        return crate::board::invalid_form();
    };
    if !csrf_valid(&headers, &form.csrfmiddlewaretoken) {
        return csrf_error();
    }
    let result = async {
        let mut db = app.db.begin().await?;
        let user = lock_board(&mut db, &app, actor, &headers).await?;
        let Some((name, before)) = sqlx::query_as::<_, (String, bool)>(
            "SELECT name, is_dino FROM tab_judge WHERE id = ? FOR UPDATE",
        )
        .bind(form.judge)
        .fetch_optional(&mut *db)
        .await?
        else {
            return Err(BoardError::Missing);
        };
        let after = form.is_dino.as_deref() == Some("on");
        if before != after {
            sqlx::query("UPDATE tab_judge SET is_dino = ? WHERE id = ?")
                .bind(after)
                .bind(form.judge)
                .execute(&mut *db)
                .await?;
            board_snapshot::record(
                &mut db,
                "judge",
                form.judge,
                user,
                name,
                json!({"is_dino": {"before": before, "after": after}}),
                false,
            )
            .await?;
        }
        db.commit().await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => access::found(JUDGES),
        Err(error) => respond_error(actor, error, JUDGES),
    }
}

pub fn invalid_form() -> Response {
    private((StatusCode::UNPROCESSABLE_ENTITY, "Invalid form submission."))
}
