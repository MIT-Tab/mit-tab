use axum::{
    Extension, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use chrono::{FixedOffset, NaiveDateTime, TimeZone, Utc};
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};

use crate::{
    App, auth::access, auth::legacy_session::Actor, auth::login, private,
    registration::form::Fields, render::legacy_html, render::legacy_html::escape,
    staff::roster_log, staff::roster_notice as staff_roster_notice, unavailable,
};

const LIST: &str = "/setup/public-change-log/";
const PAGE_SIZE: u64 = 30;

pub fn routes() -> Router<App> {
    Router::new()
        .route(LIST, get(list))
        .route("/setup/public-change-log/{id}/", get(edit).post(update))
}

#[derive(Deserialize)]
struct Filter {
    kind: Option<String>,
    page: Option<String>,
}

type Row = (i32, String, String, bool, NaiveDateTime);

#[derive(Serialize)]
struct Entry {
    pk: i32,
    kind: String,
    get_list_kind_display: &'static str,
    message: String,
    involves_debaters: bool,
    local_time: String,
    timestamp_est: String,
}

impl From<Row> for Entry {
    fn from((id, kind, message, involves_debaters, created_at): Row) -> Self {
        let local = created_at.and_utc().with_timezone(&est());
        let display = if kind == "teams" { "Teams" } else { "Judges" };
        Self {
            pk: id,
            kind,
            get_list_kind_display: display,
            message,
            involves_debaters,
            local_time: local.format("%Y-%m-%dT%H:%M").to_string(),
            timestamp_est: local.format("%B %-d, %Y, %-I:%M %p EST").to_string(),
        }
    }
}

fn est() -> FixedOffset {
    FixedOffset::west_opt(5 * 3600).expect("valid fixed EST offset")
}

async fn list(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let shell = legacy_html::shell(&mut db, actor, LIST).await?;
        let logging_enabled = roster_log::enabled(&mut db).await?;
        let state = sqlx::query_scalar::<_, i32>(
            "SELECT id FROM tab_publicrosterlogstate WHERE id = 1",
        )
        .fetch_optional(&mut *db)
        .await?
        .is_some();
        let kind = filter
            .kind
            .as_deref()
            .filter(|kind| matches!(*kind, "teams" | "judges"));
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tab_publicrosterchange WHERE (? IS NULL OR list_kind = ?)",
        )
        .bind(kind)
        .bind(kind)
        .fetch_one(&mut *db)
        .await?;
        let num_pages = (count.max(0) as u64).div_ceil(PAGE_SIZE).max(1);
        let number = filter
            .page
            .and_then(|value| value.parse::<i64>().ok())
            .map_or(1, |value| {
                if value < 1 {
                    1
                } else {
                    (value as u64).min(num_pages)
                }
            });
        let entries: Vec<_> = sqlx::query_as::<_, Row>(
            "SELECT id, list_kind, message, involves_debaters, created_at FROM tab_publicrosterchange
             WHERE (? IS NULL OR list_kind = ?) ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(kind)
        .bind(kind)
        .bind(PAGE_SIZE)
        .bind((number - 1) * PAGE_SIZE)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .map(Entry::from)
        .collect();
        db.commit().await?;
        let page = context! {
            entries,
            number,
            has_other_pages => num_pages > 1,
            has_previous => number > 1,
            previous_page_number => number.saturating_sub(1),
            has_next => number < num_pages,
            next_page_number => number + 1,
            paginator => context! { num_pages },
        };
        Ok::<_, sqlx::Error>(staff_roster_notice::render(
            &app,
            &headers,
            LIST,
            "tab/roster_log.html",
            shell,
            context! {
                page,
                kind => kind.unwrap_or(""),
                state,
                logging_enabled,
            },
            StatusCode::OK,
        ))
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

fn edit_fields(
    kind: &str,
    message: &str,
    occurred_at: &str,
    involves_debaters: bool,
    errors: [Option<&'static str>; 3],
) -> Vec<Value> {
    let list_attrs = if errors[0].is_some() {
        r#"class="form-control is-invalid" aria-invalid="true" aria-describedby="id_list_kind_error""#
    } else {
        r#"class="form-control""#
    };
    let mut list_input =
        format!(r#"<select name="list_kind" {list_attrs} required id="id_list_kind">"#);
    for (value, label) in [("", "---------"), ("teams", "Teams"), ("judges", "Judges")] {
        let selected = if kind == value { " selected" } else { "" };
        list_input.push_str(&format!(
            "\n  <option value=\"{value}\"{selected}>{label}</option>\n"
        ));
    }
    list_input.push_str("\n</select>");
    let list_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_list_kind">Public list:</label>"#.into()),
        input => list_input,
        errors => errors[0].into_iter().collect::<Vec<_>>(),
        error_id => errors[0].map(|_| "id_list_kind_error"),
        checkbox => false,
    };

    let msg_attrs = if errors[1].is_some() {
        r#"class="form-control is-invalid" aria-invalid="true" aria-describedby="id_message_error""#
    } else {
        r#"class="form-control""#
    };
    let msg_input = format!(
        "<textarea name=\"message\" cols=\"40\" rows=\"4\" {msg_attrs} required id=\"id_message\">\n{}</textarea>",
        escape(message),
    );
    let msg_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_message">Message:</label>"#.into()),
        input => msg_input,
        errors => errors[1].into_iter().collect::<Vec<_>>(),
        error_id => errors[1].map(|_| "id_message_error"),
        checkbox => false,
    };

    let time_attrs = if errors[2].is_some() {
        r#"class="form-control is-invalid" aria-invalid="true" aria-describedby="id_occurred_at_helptext id_occurred_at_error""#
    } else {
        r#"class="form-control" aria-describedby="id_occurred_at_helptext""#
    };
    let time_value = if occurred_at.is_empty() {
        String::new()
    } else {
        format!(r#" value="{}""#, escape(occurred_at))
    };
    let time_input = format!(
        r#"<input type="datetime-local" name="occurred_at"{time_value} {time_attrs} required id="id_occurred_at">"#,
    );
    let time_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_occurred_at">Date and time (EST):</label>"#.into()),
        input => time_input,
        help_text => "Fixed EST (UTC\u{2212}5), including during daylight saving time.",
        help_id => "id_occurred_at_helptext",
        errors => errors[2].into_iter().collect::<Vec<_>>(),
        error_id => errors[2].map(|_| "id_occurred_at_error"),
        checkbox => false,
    };

    let checked = if involves_debaters { " checked" } else { "" };
    let debaters_input = format!(
        r#"<input type="checkbox" name="involves_debaters" class="form-check-input" aria-describedby="id_involves_debaters_helptext" id="id_involves_debaters"{checked}>"#,
    );
    let debaters_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_involves_debaters">Contains debater names:</label>"#.into()),
        input => debaters_input,
        help_text => "Hide this entry when debater names are private.",
        help_id => "id_involves_debaters_helptext",
        errors => Vec::<&str>::new(),
        checkbox => true,
    };

    vec![list_field, msg_field, time_field, debaters_field]
}

async fn edit(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i32>,
    headers: HeaderMap,
) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let Some(row) = sqlx::query_as::<_, Row>(
            "SELECT id, list_kind, message, involves_debaters, created_at FROM tab_publicrosterchange WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        else {
            db.commit().await?;
            return Ok(missing());
        };
        let path = format!("{LIST}{id}/");
        let shell = legacy_html::shell(&mut db, actor, &path).await?;
        db.commit().await?;
        let may_delete = access::allowed_permission(&app, actor, "delete_publicrosterchange").await?;
        let Ok(csrf) = login::TemplateCsrf::new(&headers) else {
            return Ok(unavailable());
        };
        let entry = Entry::from(row);
        let visible_fields = edit_fields(
            &entry.kind,
            &entry.message,
            &entry.local_time,
            entry.involves_debaters,
            [None, None, None],
        );
        let mut response = legacy_html::render(
            "tab/edit_roster_log.html",
            shell,
            context! {
                csrf_input => csrf.input(),
                form => context! { visible_fields },
                entry,
                perms => context! { tab => context! { delete_publicrosterchange => may_delete } },
            },
            StatusCode::OK,
        );
        csrf.set_cookie(&mut response, &headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

async fn update(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i32>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let fields = Fields::parse(&body);
    if !login::valid_csrf(&headers, fields.get("csrfmiddlewaretoken")) {
        return login::csrf_error();
    }
    if fields.get("action") == "delete" {
        match access::allowed_permission(&app, actor, "delete_publicrosterchange").await {
            Ok(true) => {}
            Ok(false) => {
                return private((
                    StatusCode::FORBIDDEN,
                    "You cannot delete public change log entries.",
                ));
            }
            Err(_) => return unavailable(),
        };
        return match sqlx::query("DELETE FROM tab_publicrosterchange WHERE id = ?")
            .bind(id)
            .execute(&app.db)
            .await
        {
            Ok(result) if result.rows_affected() == 1 => {
                staff_roster_notice::saved(&app, &headers, LIST, "Public change log entry deleted.")
            }
            Ok(_) => missing(),
            Err(_) => unavailable(),
        };
    }

    let kind = fields.get("list_kind");
    let message = fields.get("message").trim();
    let stamp = fields.get("occurred_at");
    let when = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M:%S"))
        .ok()
        .and_then(|value| est().from_local_datetime(&value).single())
        .map(|value| value.with_timezone(&Utc).naive_utc());
    let kind_error = (!matches!(kind, "teams" | "judges")).then_some("Select a valid choice.");
    let message_error = message.is_empty().then_some("This field is required.");
    let time_error = when.is_none().then_some("Enter a valid date/time.");
    let hidden = fields.flag("involves_debaters");
    if kind_error.is_some() || message_error.is_some() || time_error.is_some() {
        let result = async {
            let mut db = app.db.begin().await?;
            let Some(row) = sqlx::query_as::<_, Row>(
                "SELECT id, list_kind, message, involves_debaters, created_at FROM tab_publicrosterchange WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            else {
                db.commit().await?;
                return Ok(missing());
            };
            let path = format!("{LIST}{id}/");
            let shell = legacy_html::shell(&mut db, actor, &path).await?;
            db.commit().await?;
            let may_delete =
                access::allowed_permission(&app, actor, "delete_publicrosterchange").await?;
            let Ok(csrf) = login::TemplateCsrf::new(&headers) else {
                return Ok(unavailable());
            };
            let entry = Entry::from(row);
            let visible_fields = edit_fields(
                kind,
                fields.get("message"),
                stamp,
                hidden,
                [kind_error, message_error, time_error],
            );
            let mut response = legacy_html::render(
                "tab/edit_roster_log.html",
                shell,
                context! {
                    csrf_input => csrf.input(),
                    form => context! { visible_fields },
                    entry,
                    perms => context! { tab => context! { delete_publicrosterchange => may_delete } },
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            );
            csrf.set_cookie(&mut response, &headers);
            Ok::<_, sqlx::Error>(response)
        }
        .await;
        return result.unwrap_or_else(|_| unavailable());
    }

    // A valid repeat submission also succeeds when MySQL reports zero changed rows.
    let mut db = match app.db.begin().await {
        Ok(db) => db,
        Err(_) => return unavailable(),
    };
    match sqlx::query_scalar::<_, i32>(
        "SELECT id FROM tab_publicrosterchange WHERE id = ? FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await
    {
        Ok(Some(_)) => {}
        Ok(None) => return missing(),
        Err(_) => return unavailable(),
    }
    let result = sqlx::query(
        "UPDATE tab_publicrosterchange SET list_kind = ?, message = ?, involves_debaters = ?, created_at = ?
         WHERE id = ?",
    )
    .bind(kind)
    .bind(message)
    .bind(hidden)
    .bind(when)
    .bind(id)
    .execute(&mut *db)
    .await;
    if result.is_ok() && db.commit().await.is_ok() {
        staff_roster_notice::saved(&app, &headers, LIST, "Public change log entry updated.")
    } else {
        unavailable()
    }
}

fn missing() -> Response {
    crate::http::support::not_found("Public change log entry not found.")
}
