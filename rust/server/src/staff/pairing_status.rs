use std::{cmp::Reverse, collections::HashMap, fmt::Write as _, future::poll_fn};

use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use minijinja::context;
use mittab_tabulation::ballots::ScoringPolicy;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Either, FromRow, MySqlConnection, Row};

use crate::{
    App, auth::access, auth::legacy_session::Actor, auth::login::TemplateCsrf,
    board::snapshot as board_snapshot, cli::tournament as tournament_maintenance,
    db::settings::Settings, db::tournament_data::TournamentData, private, render::legacy_html,
    staff::pairing::ChangeError, staff::room_assignment::seeded_key,
};

#[derive(Serialize)]
struct Named {
    id: i32,
    name: String,
}

#[derive(Serialize)]
struct Team {
    id: i32,
    display_backend: String,
}

#[derive(Serialize)]
pub(crate) struct Judge {
    id: i32,
    name: String,
    rank: String,
    wing_only: bool,
    request_wing: bool,
    no_wings: bool,
    has_rank: bool,
    high_rank: bool,
    manual_label: Option<String>,
    rejudge_count: i64,
}

impl Judge {
    pub(crate) fn from_row(
        id: i32,
        name: String,
        rank: String,
        wing_only: bool,
        request_wing: bool,
        no_wings: bool,
    ) -> Self {
        let numeric = rank.parse::<f64>().unwrap_or_default();
        Self {
            id,
            name,
            rank,
            wing_only,
            request_wing,
            no_wings,
            has_rank: numeric != 0.0,
            high_rank: numeric > 5.0,
            manual_label: None,
            rejudge_count: 0,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ManualEvent {
    label: &'static str,
    user_display: String,
    note: String,
}

#[derive(Serialize)]
struct Pairing {
    id: i32,
    gov_team: Team,
    opp_team: Team,
    chair_id: Option<i32>,
    room: Option<Named>,
    victor: i32,
    judges: Vec<Judge>,
    manual_team_positions: Vec<&'static str>,
    manual_events: Vec<ManualEvent>,
    #[serde(skip)]
    seeds: (i32, i32),
}

pub async fn render(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    path: &str,
    selected: Option<i32>,
    success: Option<String>,
) -> Result<Response, ChangeError> {
    // This projection contains judge calibration. Board uses its own pairing view.
    if !matches!(actor, Actor::User { board: false, .. }) {
        return Ok(access::access_denied());
    }
    let mut db = app.db.acquire().await?;
    // Load pairing + shell settings and shell flags in 1 round-trip.
    const PRELUDE_SQL: &str = "
        SELECT `key`, value, value_string FROM tab_tabsettings
        WHERE `key` IN (
            'cur_round','tot_rounds','lenient_late','pairing_released',
            'theme_color','judges_public','teams_public','motions_enabled',
            'var_teams_visible','nov_teams_visible','publish_tab_cards_with_first_outround'
        ) ORDER BY id;
        SELECT EXISTS(SELECT 1 FROM tab_round),
          COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 0), -1),
          COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 1), -1),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug = 'team' AND display_type = 'ranking' AND is_enabled = TRUE),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug IN ('varsity','novice') AND display_type = 'ranking' AND is_enabled = TRUE),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE display_type = 'ballot' AND is_enabled = TRUE);
    ";
    let mut setting_rows = Vec::with_capacity(12);
    let mut shell_flags: Option<legacy_html::ShellFlags> = None;
    {
        let mut stream = sqlx::raw_sql(PRELUDE_SQL).fetch_many(&mut *db);
        let mut set = 0usize;
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item? else {
                set += 1;
                continue;
            };
            match set {
                0 => setting_rows.push(FromRow::from_row(&row)?),
                1 => shell_flags = Some(FromRow::from_row(&row)?),
                _ => {}
            }
        }
    }
    let settings = Settings::from_rows(setting_rows);
    let shell_flags = shell_flags.unwrap_or((false, -1, -1, false, false, false));
    let current = settings.integer("cur_round", 1).saturating_sub(1);
    let round_number = selected.unwrap_or(current);
    if selected.is_some() && !(1..=current).contains(&round_number) {
        return Ok(private((StatusCode::NOT_FOUND, "Round not found.")));
    }
    let shell = legacy_html::shell_from_parts(&mut db, actor, path, &settings, shell_flags).await?;
    let StatusBatch {
        mut round_info,
        missing_tags,
        round_numbers,
        teams,
        excluded_judges,
        non_checkins,
        rooms,
        schools,
    } = load_status_batch(&mut db, round_number).await?;
    sort_pairings(&mut db, &settings, round_number, &mut round_info).await?;
    drop(db);

    let warnings = if missing_tags.is_empty() {
        Vec::new()
    } else {
        round_info
            .iter()
            .filter_map(|pairing| {
                let room = pairing.room.as_ref()?;
                let tags = missing_tags.get(&pairing.id)?;
                let plural = if tags.len() > 1 { "s" } else { "" };
                Some(format!(
                    "{} vs {} requires tag{plural} {} that are not assigned to room {}",
                    pairing.gov_team.display_backend,
                    pairing.opp_team.display_backend,
                    tags.join(", "),
                    room.name
                ))
            })
            .collect()
    };

    let excluded_teams_no_bye: Vec<_> = teams
        .iter()
        .filter(|(_, _, bye)| !bye)
        .map(|(id, name, _)| Named {
            id: *id,
            name: name.clone(),
        })
        .collect();
    let teams: Vec<_> = teams
        .into_iter()
        .map(|(id, name, _)| Named { id, name })
        .collect();
    let rooms: Vec<_> = rooms
        .into_iter()
        .map(|(id, name)| Named { id, name })
        .collect();
    let schools: Vec<_> = schools
        .into_iter()
        .map(|(id, name)| Named { id, name })
        .collect();
    let size = teams
        .len()
        .max(excluded_judges.len())
        .max(non_checkins.len());
    let excluded_people = (0..size)
        .map(|index| {
            (
                teams.get(index),
                excluded_judges.get(index),
                non_checkins.get(index),
                rooms.get(index),
            )
        })
        .collect::<Vec<_>>();
    let messages: Vec<_> = success
        .into_iter()
        .map(|text| context! { text, tags => "success", level => 25 })
        .collect();
    let judges_assigned = round_info.iter().all(|pairing| !pairing.judges.is_empty());
    let rooms_assigned = round_info.iter().all(|pairing| pairing.room.is_some());
    let pairing_cards_html = render_pairing_cards_html(&round_info);
    let csrf = TemplateCsrf::new(headers).map_err(|_| ChangeError::Storage)?;
    let mut response = crate::staff::roster_notice::render(
        app,
        headers,
        path,
        "pairing/pairing_control.html",
        shell,
        context! {
            csrf_input => csrf.input(), messages,
            round_number, round_numbers,
            warnings, pairing_cards_html,
            tot_rounds => settings.integer("tot_rounds", 5),
            pairing_released => settings.integer("pairing_released", 0) == 1,
            judges_assigned,
            rooms_assigned,
            simulate_round_button => tournament_maintenance::simulation_enabled(),
            num_excluded => excluded_teams_no_bye.len(),
            excluded_teams_no_bye,
            excluded_teams => &teams,
            excluded_judges => &excluded_judges,
            non_checkins => &non_checkins,
            available_rooms => &rooms,
            excluded_people,
            all_schools => schools,
            judge_slots => [1, 2, 3],
        },
        StatusCode::OK,
    );
    csrf.set_cookie(&mut response, headers);
    Ok(response)
}

fn render_pairing_cards_html(pairings: &[Pairing]) -> String {
    let mut out = String::with_capacity(pairings.len() * 4800 + 256);
    for pairing in pairings {
        let id = pairing.id;
        let gov_id = pairing.gov_team.id;
        let opp_id = pairing.opp_team.id;
        out.push_str("\n      <div class=\"col-xl-6\">\n      <div class=\"card bg-light pairing-card mb-3\">\n  <div class=\"card-body container-fluid\">\n    <div class=\"row\" round-id=\"");
        let _ = write!(out, "{id}");
        out.push_str("\">\n\n      <div class=\"col-5\">\n        \n        <table class=\"table table-borderless table-sm mb-0 team-table\">\n          <tr>\n            <td>\n              <h6 class=\"gov-team");
        if pairing.manual_team_positions.contains(&"gov") {
            out.push_str(" manual-team");
        }
        out.push_str("\">\n                <a href=\"/team/");
        let _ = write!(out, "{gov_id}");
        out.push_str("\" class=\"text-dark team-link\">\n                  ");
        legacy_html::write_escaped_html(&mut out, &pairing.gov_team.display_backend);
        out.push_str("\n                </a>\n                <small>\n                  <abbr title=\"Gov Team\" class=\"attribute\">GOV</abbr>\n\n                  <span class=\"team-assign-button\"\n                    round-id=");
        let _ = write!(out, "{id}");
        out.push_str("\n                    position=\"gov\"\n                    team-id=");
        let _ = write!(out, "{gov_id}");
        out.push_str(">\n                    <a class=\"dropdown-toggle team-toggle text-dark\"\n                        data-ui-dropdown\n                        href=\"#\"\n                        title=\"Swap teams\">\n                      <span class=\"caret\"></span>\n                    </a>\n                    <ul class=\"dropdown-menu\"></ul>\n                  </span>\n                  <br/>\n                  <a class=\"text-muted team tabcard pt-1\" team-id=");
        let _ = write!(out, "{gov_id}");
        out.push_str(">\n                    Loading results...\n                  </a>\n                </small>\n              </h6>\n            </td>\n          </tr>\n          <tr>\n            <td>\n              <h6 class=\"opp-team");
        if pairing.manual_team_positions.contains(&"opp") {
            out.push_str(" manual-team");
        }
        out.push_str("\">\n                <a href=\"/team/");
        let _ = write!(out, "{opp_id}");
        out.push_str("\" class=\"team-link text-dark\">\n                  ");
        legacy_html::write_escaped_html(&mut out, &pairing.opp_team.display_backend);
        out.push_str("\n                </a>\n                <small>\n                  <abbr title=\"Opp Team\" class=\"attribute\">OPP</abbr>\n\n                  <span class=\"team-assign-button\"\n                    round-id=");
        let _ = write!(out, "{id}");
        out.push_str("\n                    position=\"opp\"\n                    team-id=");
        let _ = write!(out, "{opp_id}");
        out.push_str(">\n                    <a class=\"dropdown-toggle team-toggle text-dark\"\n                        data-ui-dropdown\n                        href=\"#\"\n                        title=\"Swap teams\">\n                      <span class=\"caret\"></span>\n                    </a>\n                    <ul class=\"dropdown-menu\"></ul>\n                  </span>\n\n                  <br/>\n                  <a class=\"text-muted team tabcard pt-1\"\n                      team-id=");
        let _ = write!(out, "{opp_id}");
        out.push_str(">\n                    Loading results...\n                  </a>\n                </small>\n              </h6>\n\n            </td>\n          </tr>\n        </table>\n        \n      </div>\n\n      <div class=\"col-4 judges\">\n        \n        \n        ");
        for judge in &pairing.judges {
            out.push_str("\n        \n        \n        <span class=\"judge-assignment");
            if judge.manual_label.is_some() {
                out.push_str(" manual-lay");
            }
            out.push_str("\"\n              round-id=\"");
            let _ = write!(out, "{id}");
            out.push_str("\"\n              judge-id=\"");
            let _ = write!(out, "{}", judge.id);
            out.push_str("\">\n          <a class=\"btn-sm btn-light judge-toggle dropdown-toggle");
            if pairing.chair_id == Some(judge.id) {
                out.push_str(" chair");
            }
            out.push_str("\"\n             data-ui-dropdown href=\"#\"\n             ");
            if let Some(label) = &judge.manual_label {
                out.push_str("title=\"");
                legacy_html::write_escaped_html(&mut out, label);
                out.push('"');
            }
            out.push_str(">\n            ");
            legacy_html::write_escaped_html(&mut out, &judge.name);
            out.push_str(" <small>(");
            legacy_html::write_escaped_html(&mut out, &judge.rank);
            out.push_str(")</small>\n            \n            ");
            if judge.rejudge_count > 1 {
                out.push_str("\n              <span class=\"badge badge-warning ml-1\">(");
                let _ = write!(out, "{}", judge.rejudge_count);
                out.push_str(")</span>\n            ");
            }
            out.push_str("\n            ");
            if judge.wing_only {
                out.push_str("\n              <span class=\"badge badge-warning badge-wing-only ml-1\">Wing Only</span>\n            ");
            }
            out.push_str("\n            ");
            if judge.request_wing {
                out.push_str("\n              <span class=\"badge badge-info ml-1\">Requests Wing</span>\n            ");
            }
            out.push_str("\n            ");
            if judge.no_wings {
                out.push_str("\n              <span class=\"badge badge-secondary ml-1\">No Wings</span>\n            ");
            }
            out.push_str("\n          </a>\n          <ul class=\"dropdown-menu\"></ul>\n        </span>\n        <br>\n        ");
        }
        out.push_str("\n        ");
        let judge_len = pairing.judges.len();
        for slot in [1usize, 2, 3] {
            out.push_str("\n        ");
            if judge_len < slot {
                out.push_str("\n        <span class=\"unassigned\" round-id=\"");
                let _ = write!(out, "{id}");
                out.push_str("\" judge-id=\"\">\n          <a class=\"btn-sm btn-light judge-toggle dropdown-toggle\" data-ui-dropdown href=\"#\">\n              N/A\n          </a>\n          <ul class=\"dropdown-menu\"></ul>\n        </span>\n        <br>\n        ");
            }
            out.push_str("\n        ");
        }
        out.push_str("\n        \n        ");
        if !pairing.manual_events.is_empty() {
            out.push_str("\n<details class=\"manual-judge-history small text-muted\">\n  <summary class=\"audit-trail-summary\">\n    <i class=\"fas fa-history\"></i> manual edits (");
            let _ = write!(out, "{}", pairing.manual_events.len());
            out.push_str(")\n  </summary>\n  <ul class=\"manual-judge-history-list\">\n    ");
            for event in &pairing.manual_events {
                out.push_str("\n    <li>");
                legacy_html::write_escaped_html(&mut out, event.label);
                out.push_str(" by ");
                legacy_html::write_escaped_html(&mut out, &event.user_display);
                if !event.note.is_empty() {
                    out.push_str(": ");
                    legacy_html::write_escaped_html(&mut out, &event.note);
                }
                out.push_str("</li>\n    ");
            }
            out.push_str("\n  </ul>\n</details>\n");
        }
        out.push_str("\n\n        \n      </div>\n\n      <div class=\"col-3 text-center\">\n        \n        ");
        let (btn_class, btn_label) = match pairing.victor {
            1 => ("btn-success", "GOV win"),
            2 => ("btn-success", "OPP win"),
            3 => ("btn-success", "GOV via Forfeit"),
            4 => ("btn-success", "OPP via Forfeit"),
            5 => ("btn-success", "All Drop"),
            6 => ("btn-success", "All Win"),
            _ => ("btn-warning", "Enter Ballot"),
        };
        out.push_str("\n        <a class=\"btn-sm btn-block ");
        out.push_str(btn_class);
        out.push_str("\" href=\"/round/");
        let _ = write!(out, "{id}");
        out.push_str("/result/\">");
        out.push_str(btn_label);
        out.push_str("</a>\n        \n        ");
        if judge_len > 1 {
            out.push_str("\n        <a class=\"btn-sm btn-block btn-warning\" href=\"/round/");
            let _ = write!(out, "{id}");
            out.push_str("/result/");
            let _ = write!(out, "{judge_len}");
            out.push_str("/\">Enter Panel</a>\n        ");
        }
        out.push_str(
            "\n        <div class=\"dropdown room\">\n          <span\n            class=\"",
        );
        if pairing.room.is_none() {
            out.push_str("unassigned");
        }
        out.push_str("\"\n            room-id=\"");
        if let Some(room) = &pairing.room {
            let _ = write!(out, "{}", room.id);
        }
        out.push_str("\"\n            round-id=\"");
        let _ = write!(out, "{id}");
        out.push_str("\"\n            outround=\"false\">\n            <a\n              class=\"btn-sm btn-block btn-light room-toggle dropdown-toggle text-wrap\"\n              href=\"#\"\n              role=\"button\"\n              id=\"roomDropdown-");
        let _ = write!(out, "{id}");
        out.push_str("\"\n              data-ui-dropdown\n              aria-haspopup=\"true\"\n              aria-expanded=\"false\"\n              style=\"white-space: normal;\">\n              <i class=\"far fa-building\"></i> ");
        if let Some(room) = &pairing.room {
            legacy_html::write_escaped_html(&mut out, &room.name);
        } else {
            out.push_str("Assign Room");
        }
        out.push_str("\n            </a>\n            <div class=\"dropdown-menu\" aria-labelledby=\"roomDropdown-");
        let _ = write!(out, "{id}");
        out.push_str("\"></div>\n          </span>\n        </div>\n        <a class=\"btn-sm btn-block btn-light\" href=\"/admin/tab/round/");
        let _ = write!(out, "{id}");
        out.push_str("/change/\">\n          <i class=\"fas fa-unlock-alt\"></i> Edit in Admin\n        </a>\n        \n      </div>\n    </div>\n    </div>\n  </div>\n\n      </div>\n      ");
    }
    out
}

async fn sort_pairings(
    db: &mut MySqlConnection,
    settings: &Settings,
    round: i32,
    rows: &mut [Pairing],
) -> Result<(), ChangeError> {
    if round == 1 {
        rows.sort_by_key(|pairing| {
            Reverse((
                pairing.seeds.0.max(pairing.seeds.1),
                pairing.seeds.0.min(pairing.seeds.1),
            ))
        });
    } else if rows.len() > 1 {
        let data = TournamentData::load(db).await?;
        let scores = data
            .scores_by_team(ScoringPolicy {
                current_round: settings.integer("cur_round", 1),
                lenient_late_through: settings.integer("lenient_late", 0),
            })
            .map_err(ChangeError::Conflict)?;
        let mut keyed: Vec<((f64, f64, f64), usize)> = rows
            .iter()
            .enumerate()
            .map(|(index, pairing)| {
                (
                    seeded_key(
                        &scores[&i64::from(pairing.gov_team.id)],
                        &scores[&i64::from(pairing.opp_team.id)],
                    ),
                    index,
                )
            })
            .collect();
        keyed.sort_by(|(a, ia), (b, ib)| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| ia.cmp(ib))
        });
        let mut order: Vec<usize> = keyed.into_iter().map(|(_, i)| i).collect();
        // Permute `rows` in place using the computed order.
        for start in 0..order.len() {
            let mut current = start;
            while order[current] != start {
                let next = order[current];
                rows.swap(current, next);
                order[current] = current;
                current = next;
            }
            order[current] = current;
        }
    }
    Ok(())
}

struct StatusBatch {
    round_info: Vec<Pairing>,
    missing_tags: HashMap<i32, Vec<String>>,
    round_numbers: Vec<i32>,
    teams: Vec<(i32, String, bool)>,
    excluded_judges: Vec<Judge>,
    non_checkins: Vec<Judge>,
    rooms: Vec<(i32, String)>,
    schools: Vec<(i32, String)>,
}

async fn load_status_batch(
    db: &mut MySqlConnection,
    round: i32,
) -> Result<StatusBatch, sqlx::Error> {
    type Round = (
        i32,
        i32,
        String,
        i32,
        i32,
        String,
        i32,
        Option<i32>,
        Option<i32>,
        Option<String>,
        i32,
    );
    type PanelRow = (i32, i32, String, String, bool, bool, bool, Option<String>);

    let batch_sql = format!(
        "SELECT STRAIGHT_JOIN r.id, g.id, g.name, g.seed, o.id, o.name, o.seed, r.chair_id, m.id, m.name, r.victor
         FROM tab_round r JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         LEFT JOIN tab_room m ON m.id = r.room_id WHERE r.round_number = {round} ORDER BY r.id;
         SELECT r.id, j.id, j.name, CAST(j.rank AS CHAR), j.wing_only, j.request_wing, j.no_wings,
            IF(manual.id IS NULL, NULL, COALESCE(u.username, 'Unknown'))
         FROM tab_round r JOIN tab_round_judges x ON x.round_id = r.id JOIN tab_judge j ON j.id = x.judge_id
         LEFT JOIN tab_manualjudgeassignment manual ON manual.round_id = r.id AND manual.judge_id = j.id
         LEFT JOIN auth_user u ON u.id = manual.created_by_id
         WHERE r.round_number = {round} ORDER BY j.name, j.id;
         SELECT old.judge_id, seen.gov_team_id, seen.opp_team_id
         FROM tab_round_judges old JOIN tab_round seen ON seen.id = old.round_id;
         SELECT CAST(a.object_id AS SIGNED), a.event_type, COALESCE(u.username, 'Unknown'), a.note
         FROM tab_auditevent a JOIN django_content_type t ON t.id = a.content_type_id
         LEFT JOIN auth_user u ON u.id = a.user_id
         WHERE t.app_label = 'tab' AND t.model = 'round'
           AND EXISTS(SELECT 1 FROM tab_round r WHERE r.id = a.object_id AND r.round_number = {round})
           AND a.event_type IN ('manual_judge_assign', 'manual_judge_remove', 'manual_chair_change')
           AND NOT EXISTS (SELECT 1 FROM tab_auditevent reset WHERE reset.object_id = a.object_id
              AND reset.content_type_id = a.content_type_id AND reset.event_type = 'judges_paired' AND reset.id > a.id)
         ORDER BY a.created_at DESC, a.id DESC;
         WITH missing AS (
            SELECT r.id, r.room_id, x.roomtag_id FROM tab_round r
            JOIN tab_team_required_room_tags x ON x.team_id IN (r.gov_team_id, r.opp_team_id)
            WHERE r.round_number = {round} AND r.room_id IS NOT NULL
            UNION
            SELECT r.id, r.room_id, x.roomtag_id FROM tab_round r
            JOIN tab_round_judges p ON p.round_id = r.id JOIN tab_judge_required_room_tags x ON x.judge_id = p.judge_id
            WHERE r.round_number = {round} AND r.room_id IS NOT NULL
         )
         SELECT m.id, tag.tag FROM missing m JOIN tab_roomtag tag ON tag.id = m.roomtag_id
         WHERE NOT EXISTS (SELECT 1 FROM tab_room_tags t WHERE t.room_id = m.room_id AND t.roomtag_id = m.roomtag_id)
         ORDER BY m.id, m.roomtag_id;
         SELECT DISTINCT round_number FROM tab_round ORDER BY round_number;
         SELECT t.id, t.name, EXISTS(SELECT 1 FROM tab_bye b WHERE b.round_number = {round} AND b.bye_team_id = t.id)
         FROM tab_team t WHERE t.checked_in = TRUE
         AND NOT EXISTS (SELECT 1 FROM tab_round r WHERE r.round_number = {round} AND t.id IN (r.gov_team_id, r.opp_team_id))
         ORDER BY t.id;
         SELECT j.id, j.name, CAST(j.rank AS CHAR),
           EXISTS(SELECT 1 FROM tab_checkin c WHERE c.judge_id = j.id AND c.round_number = {round})
         FROM tab_judge j WHERE NOT EXISTS (SELECT 1 FROM tab_round_judges x
              JOIN tab_round r ON r.id = x.round_id WHERE r.round_number = {round} AND x.judge_id = j.id)
         ORDER BY j.name, j.id;
         SELECT m.id, m.name FROM tab_room m WHERE m.rank <> 0 AND NOT EXISTS (
            SELECT 1 FROM tab_round r WHERE r.round_number = {round} AND r.room_id = m.id
         ) ORDER BY m.name, m.id;
         SELECT id, name FROM tab_school ORDER BY name, id;"
    );

    let mut round_rows: Vec<Round> = Vec::new();
    let mut panel_rows: Vec<PanelRow> = Vec::new();
    let mut judge_team_counts: HashMap<(i32, i32), i64> = HashMap::with_capacity(512);
    let mut events: HashMap<i32, Vec<ManualEvent>> = HashMap::new();
    let mut missing_tags: HashMap<i32, Vec<String>> = HashMap::new();
    let mut round_numbers: Vec<i32> = Vec::new();
    let mut teams: Vec<(i32, String, bool)> = Vec::new();
    let mut excluded_judges: Vec<Judge> = Vec::new();
    let mut non_checkins: Vec<Judge> = Vec::new();
    let mut rooms: Vec<(i32, String)> = Vec::new();
    let mut schools: Vec<(i32, String)> = Vec::new();

    {
        let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(&mut *db);
        let mut set = 0usize;
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item? else {
                set += 1;
                continue;
            };
            match set {
                0 => round_rows.push(FromRow::from_row(&row)?),
                1 => panel_rows.push(FromRow::from_row(&row)?),
                2 => {
                    let (judge_id, gov_id, opp_id): (i32, i32, i32) = FromRow::from_row(&row)?;
                    *judge_team_counts.entry((judge_id, gov_id)).or_default() += 1;
                    if opp_id != gov_id {
                        *judge_team_counts.entry((judge_id, opp_id)).or_default() += 1;
                    }
                }
                3 => {
                    let (id, kind, user_display, note): (i32, String, String, String) =
                        FromRow::from_row(&row)?;
                    let label = match kind.as_str() {
                        "manual_judge_assign" => "Manual judge assignment",
                        "manual_judge_remove" => "Manual judge removal",
                        _ => "Manual chair change",
                    };
                    events.entry(id).or_default().push(ManualEvent {
                        label,
                        user_display,
                        note,
                    });
                }
                4 => {
                    let (id, tag): (i32, String) = FromRow::from_row(&row)?;
                    missing_tags.entry(id).or_default().push(tag);
                }
                5 => round_numbers.push(row.try_get(0)?),
                6 => teams.push(FromRow::from_row(&row)?),
                7 => {
                    let (id, name, rank, checked): (i32, String, String, bool) =
                        FromRow::from_row(&row)?;
                    let judge = Judge::from_row(id, name, rank, false, false, false);
                    if checked {
                        excluded_judges.push(judge);
                    } else {
                        non_checkins.push(judge);
                    }
                }
                8 => rooms.push(FromRow::from_row(&row)?),
                9 => schools.push(FromRow::from_row(&row)?),
                _ => {}
            }
        }
    }

    let mut edits = if round_rows.is_empty() {
        None
    } else {
        Some(board_snapshot::histories(db, "round").await?)
    };

    let team_pair_by_round: HashMap<i32, (i32, i32)> = round_rows
        .iter()
        .map(|row| (row.0, (row.1, row.4)))
        .collect();
    let mut panels: HashMap<i32, Vec<Judge>> = HashMap::with_capacity(round_rows.len());
    for (round_id, id, name, rank, wing, request, no_wings, manual) in panel_rows {
        let mut judge = Judge::from_row(id, name, rank, wing, request, no_wings);
        judge.manual_label = manual.map(|user| format!("Manually assigned by {user}"));
        if let Some(&(gov_id, opp_id)) = team_pair_by_round.get(&round_id) {
            let gov_count = judge_team_counts.get(&(id, gov_id)).copied().unwrap_or(0);
            let opp_count = judge_team_counts.get(&(id, opp_id)).copied().unwrap_or(0);
            judge.rejudge_count = gov_count.max(opp_count);
        }
        panels.entry(round_id).or_default().push(judge);
    }

    let round_info: Vec<Pairing> = round_rows
        .into_iter()
        .map(
            |(
                id,
                gov,
                government,
                gov_seed,
                opp,
                opposition,
                opp_seed,
                chair_id,
                room,
                room_name,
                victor,
            )| {
                let mut manual_team_positions = Vec::new();
                if let Some(edits) = edits.as_mut() {
                    let edit = edits.take_staff_edits(id);
                    if edit.gov {
                        manual_team_positions.push("gov");
                    }
                    if edit.opp {
                        manual_team_positions.push("opp");
                    }
                }
                Pairing {
                    id,
                    chair_id,
                    victor,
                    manual_team_positions,
                    seeds: (gov_seed, opp_seed),
                    gov_team: Team {
                        id: gov,
                        display_backend: government,
                    },
                    opp_team: Team {
                        id: opp,
                        display_backend: opposition,
                    },
                    room: room.zip(room_name).map(|(id, name)| Named { id, name }),
                    judges: panels.remove(&id).unwrap_or_default(),
                    manual_events: events.remove(&id).unwrap_or_default(),
                }
            },
        )
        .collect();

    Ok(StatusBatch {
        round_info,
        missing_tags,
        round_numbers,
        teams,
        excluded_judges,
        non_checkins,
        rooms,
        schools,
    })
}

pub(crate) async fn manual_events(
    db: &mut MySqlConnection,
    scope: board_snapshot::Pairings,
) -> Result<HashMap<i32, Vec<ManualEvent>>, sqlx::Error> {
    let (model, round_number) = match scope {
        board_snapshot::Pairings::Inround(round_number) => ("round", Some(round_number)),
        board_snapshot::Pairings::Outround => ("outround", None),
    };
    let mut events: HashMap<_, Vec<_>> = HashMap::new();
    for (id, kind, user_display, note) in sqlx::query_as::<_, (i32, String, String, String)>(
        "SELECT CAST(a.object_id AS SIGNED), a.event_type, COALESCE(u.username, 'Unknown'), a.note
         FROM tab_auditevent a JOIN django_content_type t ON t.id = a.content_type_id
         LEFT JOIN auth_user u ON u.id = a.user_id
         WHERE t.app_label = 'tab' AND t.model = ?
           AND (? IS NULL OR EXISTS(SELECT 1 FROM tab_round r WHERE r.id = a.object_id AND r.round_number = ?))
           AND a.event_type IN ('manual_judge_assign', 'manual_judge_remove', 'manual_chair_change')
           AND NOT EXISTS (SELECT 1 FROM tab_auditevent reset WHERE reset.object_id = a.object_id
              AND reset.content_type_id = a.content_type_id AND reset.event_type = 'judges_paired' AND reset.id > a.id)
         ORDER BY a.created_at DESC, a.id DESC",
    ).bind(model).bind(round_number).bind(round_number).fetch_all(db).await? {
        let label = match kind.as_str() {
            "manual_judge_assign" => "Manual judge assignment",
            "manual_judge_remove" => "Manual judge removal",
            _ => "Manual chair change",
        };
        events.entry(id).or_default().push(ManualEvent { label, user_display, note });
    }
    Ok(events)
}
