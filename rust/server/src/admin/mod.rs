pub mod accounts;
pub mod auth_pages;
pub mod cascade;
pub mod changelist;
pub mod html;
pub mod model_data;
pub mod model_forms;
pub mod model_list;
pub mod records;
pub mod registration_inlines;
pub mod repairs;
pub mod scores;

use axum::{
    Extension, Router,
    extract::{Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use minijinja::context;

use crate::{
    App,
    admin::accounts as admin_accounts,
    admin::changelist as admin_changelist,
    admin::html as admin_html,
    admin::records as admin_records,
    auth::access,
    auth::legacy_session::{self, Actor},
    integrations::diagnostics,
    private,
    render::legacy_html,
    unavailable,
};

pub fn routes() -> Router<App> {
    let records = [
        "/admin/tab/auditevent/add/",
        "/admin/tab/auditevent/{id}/delete/",
        "/admin/tab/manualjudgeassignment/add/",
        "/admin/tab/manualjudgeassignment/{id}/delete/",
    ]
    .into_iter()
    .fold(Router::new(), |router, path| {
        router.route(path, get(deny_readonly).post(deny_readonly))
    });
    Router::new()
        .route("/admin", get(login))
        .route("/admin/", get(index))
        .route("/admin/login/", get(login))
        .route("/admin/jsi18n/", get(diagnostics::js_catalog))
        .route("/admin/{application}/", get(app_index))
        .route("/admin/{application}/{model}/", get(model))
        .route(
            "/admin/{application}/{model}/{id}/change/",
            get(change).post(readonly_write),
        )
        .route("/admin/{application}/{model}/{id}/history/", get(history))
        .merge(records)
        .merge(admin_accounts::routes())
        .merge(crate::admin::scores::routes())
        .merge(crate::admin::model_forms::routes())
}

async fn index(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let shell = match admin_html::Shell::load(&app, actor, &headers, "/admin/").await {
        Ok(shell) => shell,
        Err(response) => return *response,
    };
    let page = context! { title => "Site administration", app_list => &shell.applications };
    shell.render("admin/index.html", page, &headers)
}

async fn app_index(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(application): Path<String>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/admin/{application}/");
    let shell = match admin_html::Shell::load(&app, actor, &headers, &path).await {
        Ok(shell) => shell,
        Err(response) => return *response,
    };
    let Some(found) = shell
        .applications
        .iter()
        .find(|app| app.app_label == application)
    else {
        return missing().await;
    };
    let page = context! {
        title => format!("{} administration", found.name),
        app_label => &found.app_label,
        app_list => vec![found],
    };
    shell.render("admin/app_index.html", page, &headers)
}

async fn login() -> Response {
    access::found("/admin/")
}

async fn model(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((application, model)): Path<(String, String)>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Some(record) = admin_records::Record::find(&application, &model) {
        return admin_records::list(&app, actor, &headers, record, raw).await;
    }
    if let Some(response) =
        admin_changelist::get(&app, actor, &headers, &application, &model, raw).await
    {
        return response;
    }
    missing().await
}

async fn change(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((application, model, id)): Path<(String, String, i32)>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Some(record) = admin_records::Record::find(&application, &model) {
        return admin_records::detail(&app, actor, &headers, record, id, raw, false).await;
    }
    missing().await
}

async fn history(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((application, model, id)): Path<(String, String, i32)>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    match admin_records::Record::find(&application, &model) {
        Some(record) => admin_records::detail(&app, actor, &headers, record, id, raw, true).await,
        None => missing().await,
    }
}

async fn readonly_write(Path(params): Path<std::collections::HashMap<String, String>>) -> Response {
    let record = params
        .get("application")
        .zip(params.get("model"))
        .and_then(|(application, model)| admin_records::Record::find(application, model));
    if record.is_some() {
        deny_readonly().await
    } else {
        private(StatusCode::METHOD_NOT_ALLOWED)
    }
}

async fn deny_readonly() -> Response {
    private((StatusCode::FORBIDDEN, "This record is read-only."))
}

async fn missing() -> Response {
    crate::http::support::not_found("Administration page not found.")
}

pub async fn fallback(State(app): State<App>, request: Request) -> Response {
    if request.uri().path().starts_with("/admin/") {
        return match access::admin_actor(&app, request.headers(), request.uri().path()).await {
            Ok(_) => missing().await,
            Err(response) => *response,
        };
    }
    let actor = if legacy_session::cookie(request.headers(), "sessionid").is_some() {
        legacy_session::actor(&app.db, request.headers(), app.django_secret.as_deref())
            .await
            .unwrap_or(Actor::Anonymous)
    } else {
        Actor::Anonymous
    };
    if matches!(actor, Actor::User { board: true, .. }) {
        return access::board_restricted(&app, request.headers()).await;
    }
    error_page(
        &app,
        actor,
        "common/404.html",
        request.uri().path(),
        StatusCode::NOT_FOUND,
    )
    .await
}

pub async fn not_found_page(app: &App, actor: Actor, path: &str) -> Response {
    error_page(app, actor, "common/404.html", path, StatusCode::NOT_FOUND).await
}

pub async fn not_found(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    not_found_page(&app, actor, "/404/").await
}

pub async fn internal_error(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
) -> Response {
    error_page(
        &app,
        actor,
        "common/500.html",
        "/500/",
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await
}

async fn error_page(
    app: &App,
    actor: Actor,
    template: &str,
    path: &str,
    status: StatusCode,
) -> Response {
    let Ok(mut db) = app.db.acquire().await else {
        return unavailable();
    };
    let Ok(shell) = legacy_html::shell(&mut db, actor, path).await else {
        return unavailable();
    };
    legacy_html::render(template, shell, context! {}, status)
}
