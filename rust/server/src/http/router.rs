use axum::{
    Router,
    http::{StatusCode, Uri, header},
    routing::get,
};

use super::App;

// Django's APPEND_SLASH accepted this long-standing staff bookmark. Redirect
// reads to the canonical route so its normal access checks still run.
async fn pairing_status_redirect(uri: Uri) -> impl axum::response::IntoResponse {
    let mut location = String::from("/pairings/status/");
    if let Some(query) = uri.query() {
        location.push('?');
        location.push_str(query);
    }
    (
        StatusCode::MOVED_PERMANENTLY,
        [(header::LOCATION, location)],
    )
}

pub(super) fn build(app: App) -> Router {
    let api_access =
        axum::middleware::from_fn_with_state(app.clone(), crate::auth::access::public_api);
    Router::new()
        .route("/api/debater-counts", get(crate::public::api::counts))
        .route(
            "/api/new-debater-data",
            get(crate::public::api::new_debaters),
        )
        .route("/api/new-schools", get(crate::public::api::new_schools))
        .route(
            "/api/varsity-team-placements",
            get(crate::public::placements::varsity),
        )
        .route(
            "/api/novice-team-placements",
            get(crate::public::placements::novice),
        )
        .route(
            "/api/non-placing-teams",
            get(crate::public::placements::non_placing),
        )
        .route(
            "/api/varsity-speaker-awards",
            get(crate::public::speakers::varsity),
        )
        .route(
            "/api/novice-speaker-awards",
            get(crate::public::speakers::novice),
        )
        .route("/api/live-results", get(crate::public::live_results::get))
        .route(
            "/api/import-results",
            get(crate::public::live_results::import),
        )
        .route_layer(api_access.clone())
        .route(
            "/healthz",
            get(super::health)
                .route_layer(api_access)
                .route_layer(axum::middleware::from_fn(super::bound_health_probe)),
        )
        .merge(
            Router::new()
                .route("/", get(crate::public::home::index))
                .route("/public/", get(crate::public::home::public_home))
                .route("/favicon.ico", get(crate::public::home::favicon))
                .route("/tournament-logo/", get(crate::public::home::logo))
                .route("/public/motions/", get(crate::staff::motions::public))
                .route(
                    "/dynamic-media/jsi18n/",
                    get(crate::integrations::diagnostics::js_catalog),
                )
                .route("/public/pairings/", get(crate::public::pairings::current))
                .route(
                    "/public/pairings/{round}/",
                    get(crate::public::pairings::previous),
                )
                .route(
                    "/public/missing-ballots/",
                    get(crate::public::pairings::missing),
                )
                .route(
                    "/public/team-rankings/",
                    get(crate::public::rankings::teams),
                )
                .route(
                    "/public/speaker-rankings/",
                    get(crate::public::rankings::speaker_page),
                )
                .route("/public/ballots/", get(crate::public::rankings::ballots))
                .route("/public/tab-cards/", get(crate::public::tab_cards::public))
                .route(
                    "/public/outrounds/{division}/",
                    get(crate::public::outrounds::page),
                )
                .route("/public/teams/", get(crate::public::rosters::teams))
                .route("/public/judges/", get(crate::public::rosters::judges))
                .route(
                    "/public/teams/expected-records/",
                    get(crate::public::rosters::records),
                )
                .route(
                    "/public/access-error/",
                    get(crate::staff::motions::public_error),
                )
                .route("/403/", get(crate::staff::motions::forbidden))
                .route("/404/", get(crate::admin::not_found))
                .route("/500/", get(crate::admin::internal_error))
                .route(
                    "/public/login/",
                    get(crate::auth::login::page).post(crate::auth::login::sign_in),
                )
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::public_tournament,
                )),
        )
        .merge(
            Router::new()
                .route(
                    "/public/staff-invite/{uid}/{token}/",
                    get(crate::staff::invites::confirm).post(crate::staff::invites::accept),
                )
                .route(
                    "/public/staff-invite/complete/",
                    get(crate::staff::invites::complete),
                )
                .route(
                    "/registration/",
                    get(crate::registration::views::new_page)
                        .post(crate::registration::views::create),
                )
                .route(
                    "/registration/edit/",
                    get(crate::registration::views::search)
                        .post(crate::registration::views::lookup),
                )
                .route(
                    "/registration/{code}/",
                    get(crate::registration::views::edit_page)
                        .post(crate::registration::views::edit),
                )
                .route(
                    "/registration/api/debaters/{school}/",
                    get(crate::registration::views::debaters),
                )
                .route(
                    "/registration/api/debater-email-status/",
                    axum::routing::post(crate::registration::views::email_status),
                )
                .route(
                    "/team_portal/",
                    get(crate::portals::team::search).post(crate::portals::team::lookup),
                )
                .route(
                    "/team_portal/{code}/",
                    get(crate::portals::team::page).post(crate::portals::team::update),
                )
                .route(
                    "/public/e-ballots/",
                    get(crate::portals::judge::search).post(crate::portals::judge::search_submit),
                )
                .route(
                    "/public/e-ballots/{code}/",
                    get(crate::portals::judge::portal).post(crate::portals::judge::availability),
                )
                .route(
                    "/public/e-ballots/{code}/current/",
                    get(crate::portals::judge::current).post(crate::portals::judge::submit),
                )
                .route(
                    "/public/e-ballots/{code}/previous/",
                    get(crate::portals::judge::previous),
                )
                .route(
                    "/public/e-ballots/{code}/submitted/",
                    get(crate::portals::judge::submitted).post(crate::portals::judge::edit_reason),
                )
                .route(
                    "/public/e-ballots/{code}/submitted/{id}/",
                    get(crate::portals::judge::submitted_one)
                        .post(crate::portals::judge::edit_reason_one),
                )
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::public_tournament,
                ))
                .layer(axum::middleware::map_response(
                    crate::portals::judge::protect_response,
                )),
        )
        .merge(
            Router::new()
                .route(
                    "/email_management/",
                    get(crate::email::admin::page).post(crate::email::admin::send),
                )
                .route(
                    "/download_judge_codes/",
                    get(crate::email::admin::judge_codes),
                )
                .route(
                    "/staff/invite/",
                    get(crate::staff::invites::page).post(crate::staff::invites::submit),
                )
                .route(
                    "/settings/public-homepage/",
                    get(crate::staff::homepage_admin::page)
                        .post(crate::staff::homepage_admin::update)
                        .layer(axum::extract::DefaultBodyLimit::max(
                            crate::staff::homepage_admin::MAX_BODY,
                        )),
                )
                .route(
                    "/registration/manage/",
                    get(crate::registration::admin::page).post(crate::registration::admin::update),
                )
                .route(
                    "/registration/manage/links/{kind}/",
                    axum::routing::post(crate::registration::admin::link_add),
                )
                .route(
                    "/registration/manage/links/{kind}/{id}/",
                    axum::routing::post(crate::registration::admin::link_edit),
                )
                .route(
                    "/registration/manage/links/{kind}/{id}/delete/",
                    axum::routing::post(crate::registration::admin::link_delete),
                )
                .route(
                    "/registration/manage/info-text/",
                    axum::routing::post(crate::registration::admin::text_add),
                )
                .route(
                    "/registration/manage/info-text/{id}/",
                    axum::routing::post(crate::registration::admin::text_edit),
                )
                .route(
                    "/registration/manage/info-text/{id}/delete/",
                    axum::routing::post(crate::registration::admin::text_delete),
                )
                .route(
                    "/setup/start-tournament/",
                    get(crate::staff::setup::page).post(crate::staff::setup::save),
                )
                .route(
                    "/setup/tournament-todo/",
                    get(crate::staff::checklist::page).post(crate::staff::checklist::save),
                )
                .route(
                    "/setup/tournament-todo/toggle/",
                    axum::routing::post(crate::staff::checklist::toggle),
                )
                .route(
                    "/settings_form",
                    get(crate::staff::settings_form::page).post(crate::staff::settings_form::save),
                )
                .route(
                    "/settings_form/",
                    get(crate::staff::settings_form::page).post(crate::staff::settings_form::save),
                )
                .route(
                    "/settings_form/viewed/",
                    axum::routing::post(crate::staff::settings_form::viewed),
                )
                .merge(crate::staff::rounds::routes())
                .merge(crate::staff::round_tools::routes())
                .merge(crate::staff::elimination::routes())
                .merge(crate::backups::views::routes())
                .route(
                    "/archive/download/",
                    get(crate::backups::legacy_archive::download),
                )
                .merge(crate::staff::roster_groups::routes())
                .merge(crate::staff::rankings::routes())
                .merge(crate::cli::tournament::routes())
                .route(
                    "/judges/speaker-points/",
                    get(crate::staff::judge_report::page),
                )
                .route("/pairings/status", get(pairing_status_redirect))
                .route("/pairings/status/", get(crate::staff::pairing::status))
                .route("/round/{round}/", get(crate::staff::pairing::previous))
                .route(
                    "/round/{round}/result/",
                    get(crate::staff::ballot_entry::single_page)
                        .post(crate::staff::ballot_entry::single),
                )
                .route(
                    "/round/{round}/result/{count}/",
                    get(crate::staff::ballot_entry::panel_page)
                        .post(crate::staff::ballot_entry::panel),
                )
                .route(
                    "/pairing/pair_round",
                    get(|| async { crate::auth::access::found("/pairing/pair_round/") }),
                )
                .route(
                    "/pairing/pair_round/",
                    get(crate::staff::pairing::pair_page).post(crate::staff::pairing::pair),
                )
                .route(
                    "/pairing/re_pair_round/",
                    get(crate::staff::pairing::repair_page).post(crate::staff::pairing::repair),
                )
                .route(
                    "/pairing/assign_rooms_to_pairing/",
                    get(crate::staff::pairing::back_to_status).post(crate::staff::pairing::rooms),
                )
                .route(
                    "/pairing/assign_judges/",
                    get(crate::staff::pairing::back_to_status).post(crate::staff::pairing::judges),
                )
                .route(
                    "/pairing/release/",
                    axum::routing::post(crate::staff::pairing::release),
                )
                .route(
                    "/rankings/public-control/",
                    get(crate::public::rankings::control).post(crate::public::rankings::update),
                )
                .route("/motions/", get(crate::staff::motions::manage))
                .route(
                    "/motions/add/",
                    get(crate::staff::motions::back_to_manage).post(crate::staff::motions::add),
                )
                .route(
                    "/motions/{id}/edit/",
                    get(crate::staff::motions::edit).post(crate::staff::motions::save),
                )
                .route(
                    "/motions/{id}/delete/",
                    get(crate::staff::motions::back_to_manage).post(crate::staff::motions::delete),
                )
                .route(
                    "/motions/{id}/toggle-published/",
                    get(crate::staff::motions::back_to_manage).post(crate::staff::motions::toggle),
                )
                .route(
                    "/motions/publish-all/",
                    get(crate::staff::motions::back_to_manage)
                        .post(crate::staff::motions::publish_all),
                )
                .route(
                    "/motions/unpublish-all/",
                    get(crate::staff::motions::back_to_manage)
                        .post(crate::staff::motions::unpublish_all),
                )
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::staff_settings,
                )),
        )
        .merge(
            Router::new()
                .route("/apda-board/", get(crate::board::home))
                .route(
                    "/apda-board/schools/export/",
                    get(crate::board::ids::export_schools),
                )
                .route(
                    "/apda-board/debaters/export/",
                    get(crate::board::ids::export_debaters),
                )
                .route(
                    "/apda-board/schools/import/",
                    axum::routing::post(crate::board::ids::import_schools),
                )
                .route(
                    "/apda-board/debaters/import/",
                    axum::routing::post(crate::board::ids::import_debaters),
                )
                .route(
                    "/apda-board/school/{id}/",
                    get(crate::board::ids::school).post(crate::board::ids::school_save),
                )
                .route(
                    "/apda-board/debater/{id}/",
                    get(crate::board::ids::debater).post(crate::board::ids::debater_save),
                )
                .route("/apda-board/inrounds/", get(crate::board::inrounds))
                .route("/apda-board/inrounds/{round}/", get(crate::board::inround))
                .route("/apda-board/outrounds/", get(crate::board::outrounds::list))
                .route(
                    "/apda-board/outrounds/pair/",
                    axum::routing::post(crate::board::outrounds::pair),
                )
                .route(
                    "/apda-board/outround/{id}/",
                    axum::routing::post(crate::board::outrounds::correct),
                )
                .route(
                    "/apda-board/judges/",
                    get(crate::board::judges).post(crate::board::update_judge),
                )
                .route("/apda-board/tab-cards/", get(crate::public::tab_cards::all))
                .route(
                    "/apda-board/tab-card/{id}/",
                    get(crate::public::tab_cards::single),
                )
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::board,
                )),
        )
        .merge(
            crate::staff::roster::routes()
                .merge(crate::staff::roster_spreadsheets::routes())
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::data_entry,
                )),
        )
        .merge(
            crate::staff::scratches::routes().route_layer(axum::middleware::from_fn_with_state(
                app.clone(),
                crate::staff::scratches::middleware,
            )),
        )
        .merge(
            Router::new()
                .route("/batch_checkin/", get(crate::staff::checkin::page))
                .route(
                    "/bulk_check_in/",
                    axum::routing::post(crate::staff::checkin::update),
                )
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::checkins,
                )),
        )
        .merge(
            Router::new()
                .route("/all_tab_cards/", get(crate::public::tab_cards::all))
                .route("/team/card/{id}/", get(crate::public::tab_cards::single))
                .route(
                    "/team/card/{id}/pretty/",
                    get(crate::public::tab_cards::single),
                )
                .route(
                    "/archive/black_rod_bundle/",
                    get(crate::public::tab_cards::bundle),
                )
                .route("/forum_post", get(crate::staff::rankings::forum))
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::staff_or_board,
                )),
        )
        .merge(crate::staff::roster_log_admin::routes().route_layer(
            axum::middleware::from_fn_with_state(app.clone(), crate::auth::access::roster_log),
        ))
        .merge(
            crate::admin::routes().route_layer(axum::middleware::from_fn_with_state(
                app.clone(),
                crate::auth::access::administration,
            )),
        )
        .merge(
            Router::new()
                .route("/silk/", get(crate::integrations::diagnostics::page))
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    crate::auth::access::administration,
                )),
        )
        .route("/theme.css", get(crate::staff::homepage_admin::theme))
        .route(
            "/accounts/logout/",
            get(crate::auth::login::sign_out).post(crate::auth::login::sign_out),
        )
        .route(
            "/admin/logout/",
            get(crate::auth::login::sign_out).post(crate::auth::login::sign_out),
        )
        .nest_service(
            "/static",
            tower_http::services::ServeDir::new(crate::render::html::static_root()),
        )
        .fallback(crate::admin::fallback)
        .layer(axum::middleware::from_fn(
            crate::integrations::telemetry::request,
        ))
        // Below the telemetry layer, because a file that never changes needs no trace.
        .route("/bundles/{digest}/{name}", get(crate::render::html::bundle))
        .with_state(app)
}
