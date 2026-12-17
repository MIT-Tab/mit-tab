use std::{
    collections::{HashMap, HashSet},
    future::poll_fn,
};

use axum::{
    Extension,
    extract::{Path, State, rejection::PathRejection},
    http::{StatusCode, Uri},
    response::Response,
};
use minijinja::context;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Either, FromRow, MySqlConnection, Row};

use crate::{
    App,
    auth::access,
    auth::legacy_session::Actor,
    db::settings::Settings,
    http::cache::{self as public_cache, Page},
    render::legacy_html,
};

const DISPLAY_SETTINGS: &[&str] = &[
    "cur_round",
    "pairing_released",
    "debaters_public",
    "var_teams_visible",
    "nov_teams_visible",
];

#[derive(Serialize)]
pub struct Team {
    pub id: i32,
    #[serde(rename = "display")]
    pub name: String,
    #[serde(rename = "debaters_display")]
    pub debaters: String,
}

#[derive(Serialize)]
struct Judge {
    name: String,
    is_chair: bool,
}

pub async fn current(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    public_cache::render_batched(
        &app,
        actor,
        Page::Pairings(None),
        async |db, version_sql| pairings(db, actor, None, version_sql).await,
    )
    .await
}

pub async fn previous(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    uri: Uri,
    round: Result<Path<String>, PathRejection>,
) -> Response {
    if let Ok(Path(raw)) = round
        && raw.bytes().all(|digit| digit.is_ascii_digit())
        && let Ok(round) = raw.parse::<i32>()
    {
        return public_cache::render_batched(
            &app,
            actor,
            Page::Pairings(Some(round)),
            async |db, version_sql| pairings(db, actor, Some(round), version_sql).await,
        )
        .await;
    }

    let result = async {
        let mut db = app.db.begin().await?;
        let response = pairing_not_found(&mut db, actor, uri.path()).await?;
        db.commit().await?;
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| crate::unavailable())
}

async fn pairing_not_found(
    db: &mut MySqlConnection,
    actor: Actor,
    path: &str,
) -> Result<Response, sqlx::Error> {
    let shell = legacy_html::shell(db, actor, path).await?;
    Ok(legacy_html::render(
        "common/404.html",
        shell,
        context! {},
        StatusCode::NOT_FOUND,
    ))
}

async fn pairings(
    db: &mut MySqlConnection,
    actor: Actor,
    selected: Option<i32>,
    version_sql: Option<&str>,
) -> Result<(Option<Vec<u8>>, Response), sqlx::Error> {
    // Execute START TRANSACTION READ ONLY, optional cache version digest, all
    // flat table scans (no subqueries or joins), and COMMIT in ONE MySQL round-trip.
    let version_stmt = version_sql
        .map(|sql| format!("{sql};\n         "))
        .unwrap_or_default();
    let batch_sql = format!(
        "START TRANSACTION READ ONLY;
         {version_stmt}SELECT `key`, value, value_string FROM tab_tabsettings
         WHERE `key` IN (
             'cur_round','pairing_released','debaters_public','var_teams_visible','nov_teams_visible',
             'theme_color','judges_public','teams_public','motions_enabled',
             'publish_tab_cards_with_first_outround'
         ) ORDER BY id;
         SELECT COALESCE(MAX(CASE WHEN type_of_round = 0 THEN num_teams END), -1),
                COALESCE(MAX(CASE WHEN type_of_round = 1 THEN num_teams END), -1)
         FROM tab_outround;
         SELECT slug, display_type FROM tab_publicdisplaysetting WHERE is_enabled = TRUE;
         SELECT id, name, checked_in FROM tab_team ORDER BY id;
         SELECT id, name FROM tab_debater ORDER BY name, id;
         SELECT team_id, debater_id FROM tab_team_debaters;
         SELECT id, round_number, gov_team_id, opp_team_id, room_id, chair_id FROM tab_round;
         SELECT round_id, judge_id FROM tab_round_judges;
         SELECT id, name FROM tab_judge ORDER BY name, id;
         SELECT id, name FROM tab_room;
         SELECT round_number, bye_team_id FROM tab_bye ORDER BY id;
         COMMIT;"
    );

    let base = if version_sql.is_some() {
        2usize
    } else {
        1usize
    };
    let expected_end = base + 12;
    let mut version: Option<Vec<u8>> = None;
    let mut setting_rows = Vec::with_capacity(12);
    let mut max_outrounds: (i32, i32) = (-1, -1);
    let mut disp_teams = false;
    let mut disp_speakers = false;
    let mut disp_ballots = false;
    let mut teams: HashMap<i32, Team> = HashMap::with_capacity(200);
    let mut checked: Vec<i32> = Vec::with_capacity(200);
    let mut debater_names: HashMap<i32, (usize, String)> = HashMap::with_capacity(400);
    let mut team_debaters: Vec<(i32, i32)> = Vec::with_capacity(400);
    type RawRoundRow = (i32, i32, i32, i32, Option<i32>, Option<i32>);
    type PairRow = (i32, i32, i32, Option<i32>, Option<i32>);
    let mut all_rounds: Vec<RawRoundRow> = Vec::with_capacity(400);
    let mut round_judge_links: Vec<(i32, i32)> = Vec::with_capacity(600);
    let mut judge_names: HashMap<i32, (usize, String)> = HashMap::with_capacity(160);
    let mut room_names: HashMap<i32, String> = HashMap::with_capacity(160);
    let mut all_byes: Vec<(i32, i32)> = Vec::new();

    {
        let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(&mut *db);
        let mut set = 0usize;
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item? else {
                set += 1;
                continue;
            };
            if version_sql.is_some() && set == 1 {
                version = row.try_get(0)?;
                continue;
            }
            match set.checked_sub(base) {
                Some(0) => setting_rows.push(FromRow::from_row(&row)?),
                Some(1) => max_outrounds = FromRow::from_row(&row)?,
                Some(2) => {
                    let (slug, display_type): (String, String) = FromRow::from_row(&row)?;
                    if display_type == "ranking" {
                        if slug == "team" {
                            disp_teams = true;
                        } else if slug == "varsity" || slug == "novice" {
                            disp_speakers = true;
                        }
                    } else if display_type == "ballot" {
                        disp_ballots = true;
                    }
                }
                Some(3) => {
                    let (id, name, is_checked): (i32, String, bool) = FromRow::from_row(&row)?;
                    if is_checked {
                        checked.push(id);
                    }
                    teams.insert(
                        id,
                        Team {
                            id,
                            name,
                            debaters: String::new(),
                        },
                    );
                }
                Some(4) => {
                    let (id, name): (i32, String) = FromRow::from_row(&row)?;
                    let rank = debater_names.len();
                    debater_names.insert(id, (rank, name));
                }
                Some(5) => team_debaters.push(FromRow::from_row(&row)?),
                Some(6) => all_rounds.push(FromRow::from_row(&row)?),
                Some(7) => round_judge_links.push(FromRow::from_row(&row)?),
                Some(8) => {
                    let (id, name): (i32, String) = FromRow::from_row(&row)?;
                    let rank = judge_names.len();
                    judge_names.insert(id, (rank, name));
                }
                Some(9) => {
                    let (id, name): (i32, String) = FromRow::from_row(&row)?;
                    room_names.insert(id, name);
                }
                Some(10) => all_byes.push(FromRow::from_row(&row)?),
                _ => {}
            }
        }
        if set != expected_end {
            return Err(sqlx::Error::Protocol(
                "Incomplete pairings read-only transaction batch".into(),
            ));
        }
    }

    let settings = Settings::from_rows(setting_rows);
    let shell_flags: legacy_html::ShellFlags = (
        !all_rounds.is_empty(),
        max_outrounds.0,
        max_outrounds.1,
        disp_teams,
        disp_speakers,
        disp_ballots,
    );
    let current = settings.integer("cur_round", 1).saturating_sub(1);
    let round = selected.unwrap_or(current);
    let path = selected.map_or("/public/pairings/".into(), |round| {
        format!("/public/pairings/{round}/")
    });
    if selected.is_some() && (round < 1 || round >= current) {
        let shell = legacy_html::shell_from_parts(db, actor, &path, &settings, shell_flags).await?;
        return Ok((
            version,
            legacy_html::render("common/404.html", shell, context! {}, StatusCode::NOT_FOUND),
        ));
    }
    if selected.is_none() && !shell_flags.0 {
        return Ok((version, access::found("/public/access-error/")));
    }

    let published = selected.is_some() || settings.integer("pairing_released", 0) == 1;
    let members_public = settings.flag("debaters_public", true);
    let var_vis = settings.integer("var_teams_visible", 256);
    let nov_vis = settings.integer("nov_teams_visible", 256);
    let nav_var = shell_flags.1 >= 0 && shell_flags.1 >= var_vis;
    let nav_nov = shell_flags.2 >= 0 && shell_flags.2 >= nov_vis;

    let mut nav_numbers: Vec<i32> = Vec::with_capacity(8);
    let mut pair_rows: Vec<PairRow> = Vec::with_capacity(100);
    for (id, round_number, gov, opp, room_id, chair_id) in all_rounds {
        if round_number <= current && !nav_numbers.contains(&round_number) {
            nav_numbers.push(round_number);
        }
        if round_number == round {
            pair_rows.push((id, gov, opp, room_id, chair_id));
        }
    }
    nav_numbers.sort_unstable();
    let byes: Vec<i32> = all_byes
        .into_iter()
        .filter_map(|(r, team_id)| (r == round).then_some(team_id))
        .collect();
    let team_count = (pair_rows.len() * 2 + byes.len()) as i64;

    let (pairing_rows_html, bye_teams, error_teams) = if published {
        if members_public {
            let mut debater_rows: Vec<(i32, usize, &str)> = Vec::with_capacity(team_debaters.len());
            for &(team_id, debater_id) in &team_debaters {
                if let Some((rank, name)) = debater_names.get(&debater_id) {
                    debater_rows.push((team_id, *rank, name.as_str()));
                }
            }
            debater_rows.sort_unstable_by_key(|&(team_id, rank, _)| (team_id, rank));
            for (id, _, name) in debater_rows {
                if let Some(team) = teams.get_mut(&id) {
                    if !team.debaters.is_empty() {
                        team.debaters.push_str(", ");
                    }
                    team.debaters.push_str(name);
                }
            }
        }
        let round_chairs: HashMap<i32, Option<i32>> = pair_rows
            .iter()
            .map(|&(id, _, _, _, chair_id)| (id, chair_id))
            .collect();
        let mut judges_by_round: HashMap<i32, Vec<(usize, Judge)>> =
            HashMap::with_capacity(pair_rows.len());
        for (round_id, judge_id) in round_judge_links {
            if let Some(&chair_id) = round_chairs.get(&round_id)
                && let Some((rank, name)) = judge_names.get(&judge_id)
            {
                judges_by_round.entry(round_id).or_default().push((
                    *rank,
                    Judge {
                        name: name.clone(),
                        is_chair: chair_id == Some(judge_id),
                    },
                ));
            }
        }
        for judges in judges_by_round.values_mut() {
            if judges.len() > 1 {
                judges.sort_unstable_by_key(|&(rank, _)| rank);
            }
        }
        pair_rows.sort_by(|left, right| {
            let left_name = teams.get(&left.1).map_or("", |t| t.name.as_str());
            let right_name = teams.get(&right.1).map_or("", |t| t.name.as_str());
            left_name.cmp(right_name).then_with(|| left.0.cmp(&right.0))
        });
        let rows: Vec<Assignment> = pair_rows
            .into_iter()
            .map(|(id, government, opposition, room_id, _)| Assignment {
                government,
                opposition,
                room: room_id.and_then(|rid| room_names.get(&rid).cloned()),
                judges: judges_by_round
                    .remove(&id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, judge)| judge)
                    .collect(),
            })
            .collect();
        let mut paired: HashSet<i32> = HashSet::with_capacity(rows.len() * 2 + byes.len());
        for row in &rows {
            paired.insert(row.government);
            paired.insert(row.opposition);
        }
        paired.extend(byes.iter().copied());
        let unpaired: Vec<_> = checked
            .into_iter()
            .filter(|id| !paired.contains(id))
            .collect();
        let rows_html = render_pairing_rows_html(&rows, &teams, members_public);
        let bye_teams: Vec<&Team> = byes.iter().filter_map(|id| teams.get(id)).collect();
        let error_teams: Vec<&Team> = unpaired.iter().filter_map(|id| teams.get(id)).collect();
        (Some(rows_html), bye_teams, error_teams)
    } else {
        (None, Vec::new(), Vec::new())
    };
    let shell = legacy_html::shell_from_parts(db, actor, &path, &settings, shell_flags).await?;
    let navigation = context! {
        pairing_round_numbers => nav_numbers,
        current_round_number => current,
        varsity_outrounds_available => nav_var,
        novice_outrounds_available => nav_nov,
    };
    let page_ctx = if let Some(pairing_rows_html) = pairing_rows_html {
        context! {
            round_number => round, pairing_exists => published, team_count,
            debater_team_memberships_public => members_public,
            pairing_rows_html,
            byes => bye_teams,
            errors => error_teams,
            ..navigation,
        }
    } else {
        context! {
            round_number => round, pairing_exists => published, team_count,
            debater_team_memberships_public => members_public,
            round_pairing => Vec::<()>::new(),
            byes => bye_teams,
            errors => error_teams,
            ..navigation,
        }
    };
    Ok((
        version,
        legacy_html::render(
            "public/pairing_display.html",
            shell,
            page_ctx,
            StatusCode::OK,
        ),
    ))
}

fn render_pairing_rows_html(
    rows: &[Assignment],
    teams: &HashMap<i32, Team>,
    members_public: bool,
) -> String {
    let mut out = String::with_capacity(rows.len() * 768 + 16);
    out.push_str("\n        ");
    for row in rows {
        let gov = &teams[&row.government];
        let opp = &teams[&row.opposition];
        out.push_str(
            "\n        <tr>\n            <td data-label=\"Government\">\n                <div class=\"team-names\">\n                    ",
        );
        legacy_html::write_escaped_html(&mut out, &gov.name);
        out.push_str("\n                </div>\n                ");
        if members_public {
            out.push_str("\n                <div class=\"member-names\">\n                    ");
            legacy_html::write_escaped_html(&mut out, &gov.debaters);
            out.push_str("\n                </div>\n                ");
        }
        out.push_str(
            "\n            </td>\n            <td data-label=\"Opposition\">\n                <div class=\"team-names\">\n                    ",
        );
        legacy_html::write_escaped_html(&mut out, &opp.name);
        out.push_str("\n                </div>\n                ");
        if members_public {
            out.push_str("\n                <div class=\"member-names\">\n                    ");
            legacy_html::write_escaped_html(&mut out, &opp.debaters);
            out.push_str("\n                </div>\n                ");
        }
        out.push_str(
            "\n            </td>\n            <td data-label=\"Judge\">\n                ",
        );
        let multi = row.judges.len() > 1;
        for judge in &row.judges {
            if multi && judge.is_chair {
                out.push_str("\n                    \n                    <b>");
                legacy_html::write_escaped_html(&mut out, &judge.name);
                out.push_str("</b><br>\n                    \n                ");
            } else {
                out.push_str("\n                    \n                    ");
                legacy_html::write_escaped_html(&mut out, &judge.name);
                out.push_str("<br>\n                    \n                ");
            }
        }
        out.push_str("\n            </td>\n            <td data-label=\"Room\">");
        if let Some(room) = &row.room {
            legacy_html::write_escaped_html(&mut out, room);
        }
        out.push_str("</td>\n        </tr>\n        ");
    }
    out
}

async fn has_inrounds(db: &mut MySqlConnection) -> Result<bool, sqlx::Error> {
    let exists = sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tab_round)")
        .fetch_one(db)
        .await?;
    Ok(exists != 0)
}

struct Assignment {
    government: i32,
    opposition: i32,
    room: Option<String>,
    judges: Vec<Judge>,
}

pub async fn missing(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    public_cache::render(&app, actor, Page::MissingBallots, async |db| {
        missing_ballots(db, actor).await
    })
    .await
}

async fn missing_ballots(db: &mut MySqlConnection, actor: Actor) -> Result<Response, sqlx::Error> {
    let settings = Settings::load(db, DISPLAY_SETTINGS).await?;
    if settings.integer("pairing_released", 0) != 1 || !has_inrounds(db).await? {
        return Ok(access::found("/public/access-error/"));
    }
    let round = settings.integer("cur_round", 1).saturating_sub(1);
    let mut rows = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
        "SELECT STRAIGHT_JOIN government.name, opposition.name, chair.name, room.name
         FROM tab_round r JOIN tab_team government ON government.id = r.gov_team_id
         JOIN tab_team opposition ON opposition.id = r.opp_team_id
         LEFT JOIN tab_judge chair ON chair.id = r.chair_id
         LEFT JOIN tab_room room ON room.id = r.room_id
         WHERE r.round_number = ? AND r.victor = 0 ORDER BY r.id",
    )
    .bind(round)
    .fetch_all(&mut *db)
    .await?;
    rows.sort_by(|left, right| {
        left.2
            .as_deref()
            .unwrap_or_default()
            .cmp(right.2.as_deref().unwrap_or_default())
    });
    let rounds: Vec<_> = rows
        .into_iter()
        .map(|(government, opposition, chair, room)| context! {
            gov_team => context! { display => government }, opp_team => context! { display => opposition },
            chair => context! { name => chair }, room => context! { name => room },
        })
        .collect();
    let shell = legacy_html::shell(db, actor, "/public/missing-ballots/").await?;
    Ok(legacy_html::render(
        "public/missing_ballots.html",
        shell,
        context! { rounds, pairing_exists => true },
        StatusCode::OK,
    ))
}
