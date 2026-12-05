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
    public_cache::render(&app, actor, Page::Pairings(None), async |db| {
        pairings(db, actor, None).await
    })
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
        return public_cache::render(&app, actor, Page::Pairings(Some(round)), async |db| {
            pairings(db, actor, Some(round)).await
        })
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
) -> Result<Response, sqlx::Error> {
    // Load display settings + shell settings + shell flags (including has_inrounds) in 1 round-trip.
    const PRELUDE_SQL: &str = "
        SELECT `key`, value, value_string FROM tab_tabsettings
        WHERE `key` IN (
            'cur_round','pairing_released','debaters_public','var_teams_visible','nov_teams_visible',
            'theme_color','judges_public','teams_public','motions_enabled',
            'publish_tab_cards_with_first_outround'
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
    let round = selected.unwrap_or(current);
    let path = selected.map_or("/public/pairings/".into(), |round| {
        format!("/public/pairings/{round}/")
    });
    if selected.is_some() && (round < 1 || round >= current) {
        let shell = legacy_html::shell_from_parts(db, actor, &path, &settings, shell_flags).await?;
        return Ok(legacy_html::render(
            "common/404.html",
            shell,
            context! {},
            StatusCode::NOT_FOUND,
        ));
    }
    if selected.is_none() && !shell_flags.0 {
        return Ok(access::found("/public/access-error/"));
    }
    let published = selected.is_some() || settings.integer("pairing_released", 0) == 1;
    let members_public = settings.flag("debaters_public", true);
    let var_vis = settings.integer("var_teams_visible", 256);
    let nov_vis = settings.integer("nov_teams_visible", 256);
    let nav_var = shell_flags.1 >= 0 && shell_flags.1 >= var_vis;
    let nav_nov = shell_flags.2 >= 0 && shell_flags.2 >= nov_vis;
    let (team_count, byes, unpaired, rows, teams, nav_numbers) = if published {
        let debater_query = if members_public {
            "SELECT m.team_id, d.name FROM tab_team_debaters m \
             JOIN tab_debater d ON d.id = m.debater_id ORDER BY m.team_id, d.name;"
        } else {
            "SELECT 0, '' WHERE 0;"
        };
        let batch_sql = format!(
            "SELECT id, name FROM tab_team;
             {debater_query}
             SELECT r.id, j.name, COALESCE(j.id = r.chair_id, 0)
                 FROM tab_round r JOIN tab_round_judges m ON m.round_id = r.id
                 JOIN tab_judge j ON j.id = m.judge_id
                 WHERE r.round_number = {round} ORDER BY r.id, j.name;
             SELECT STRAIGHT_JOIN r.id, r.gov_team_id, r.opp_team_id, government.name, room.name
                 FROM tab_round r JOIN tab_team government ON government.id = r.gov_team_id
                 LEFT JOIN tab_room room ON room.id = r.room_id
                 WHERE r.round_number = {round} ORDER BY r.id;
             SELECT bye_team_id FROM tab_bye WHERE round_number = {round} ORDER BY id;
             SELECT id FROM tab_team WHERE checked_in = TRUE ORDER BY id;
             SELECT DISTINCT round_number FROM tab_round WHERE round_number <= {current} ORDER BY round_number;"
        );
        let mut teams: HashMap<i32, Team> = HashMap::with_capacity(200);
        let mut judges_by_round: HashMap<i32, Vec<Judge>> = HashMap::with_capacity(100);
        let mut pair_rows: Vec<(i32, i32, i32, String, Option<String>)> = Vec::with_capacity(100);
        let mut byes: Vec<i32> = Vec::new();
        let mut checked: Vec<i32> = Vec::with_capacity(200);
        let mut nav_numbers: Vec<i32> = Vec::with_capacity(8);

        {
            let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(&mut *db);
            let mut set = 0usize;
            while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                let Either::Right(row) = item? else {
                    set += 1;
                    continue;
                };
                match set {
                    0 => {
                        let (id, name): (i32, String) = FromRow::from_row(&row)?;
                        teams.insert(
                            id,
                            Team {
                                id,
                                name,
                                debaters: String::new(),
                            },
                        );
                    }
                    1 => {
                        let (id, name): (i32, String) = FromRow::from_row(&row)?;
                        if let Some(team) = teams.get_mut(&id) {
                            if !team.debaters.is_empty() {
                                team.debaters.push_str(", ");
                            }
                            team.debaters.push_str(&name);
                        }
                    }
                    2 => {
                        let (id, name, chair): (i32, String, i64) = FromRow::from_row(&row)?;
                        judges_by_round.entry(id).or_default().push(Judge {
                            name,
                            is_chair: chair != 0,
                        });
                    }
                    3 => pair_rows.push(FromRow::from_row(&row)?),
                    4 => byes.push(row.try_get(0)?),
                    5 => checked.push(row.try_get(0)?),
                    6 => nav_numbers.push(row.try_get(0)?),
                    _ => {}
                }
            }
        }
        pair_rows.sort_by(|left, right| left.3.cmp(&right.3));
        let rows: Vec<Assignment> = pair_rows
            .into_iter()
            .map(|(id, government, opposition, _, room)| Assignment {
                government,
                opposition,
                room,
                judges: judges_by_round.remove(&id).unwrap_or_default(),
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
        (
            (rows.len() * 2 + byes.len()) as i64,
            byes,
            unpaired,
            rows,
            teams,
            nav_numbers,
        )
    } else {
        let size = sqlx::query_scalar::<_, i64>(
            "SELECT 2 * (SELECT COUNT(*) FROM tab_round WHERE round_number = ?)
                   + (SELECT COUNT(*) FROM tab_bye WHERE round_number = ?)",
        )
        .bind(round)
        .bind(round)
        .fetch_one(&mut *db)
        .await?;
        let numbers = sqlx::query_scalar::<_, i32>(
            "SELECT DISTINCT round_number FROM tab_round WHERE round_number <= ? ORDER BY round_number",
        )
        .bind(current)
        .fetch_all(&mut *db)
        .await?;
        (
            size,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            HashMap::new(),
            numbers,
        )
    };
    let round_pairing: Vec<_> = rows
        .into_iter()
        .map(|row| {
            context! {
                gov_team => &teams[&row.government], opp_team => &teams[&row.opposition],
                room => context! { name => row.room }, judges => row.judges,
            }
        })
        .collect();
    let shell = legacy_html::shell_from_parts(db, actor, &path, &settings, shell_flags).await?;
    let navigation = context! {
        pairing_round_numbers => nav_numbers,
        current_round_number => current,
        varsity_outrounds_available => nav_var,
        novice_outrounds_available => nav_nov,
    };
    Ok(legacy_html::render(
        "public/pairing_display.html",
        shell,
        context! {
            round_number => round, pairing_exists => published, team_count,
            debater_team_memberships_public => members_public, round_pairing,
            byes => byes.iter().filter_map(|id| teams.get(id)).collect::<Vec<_>>(),
            errors => unpaired.iter().filter_map(|id| teams.get(id)).collect::<Vec<_>>(),
            ..navigation,
        },
        StatusCode::OK,
    ))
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
