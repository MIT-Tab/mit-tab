use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::poll_fn,
};

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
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
    http::cache::{self as public_cache, Page, PublicCache},
    public::bracket_display,
    public::pairings::Team,
    render::legacy_html,
};

#[derive(Clone, Serialize)]
pub struct Judge {
    pub name: String,
    pub is_chair: bool,
}

pub struct Match<'a> {
    pub id: i32,
    pub size: i32,
    pub gov: &'a Team,
    pub opp: &'a Team,
    pub room: Option<String>,
    pub judges: Vec<Judge>,
    pub victor: i32,
    pub sidelock: bool,
    pub choice: i32,
}

impl Match<'_> {
    fn display(&self) -> minijinja::Value {
        context! {
            gov_team => self.gov, opp_team => self.opp, judges => &self.judges,
            room => context! {name => &self.room}, sidelock => self.sidelock, choice => self.choice,
        }
    }
}

struct Metadata {
    id: i32,
    size: i32,
    gov: i32,
    opp: i32,
    room: Option<String>,
    judges: Vec<Judge>,
    victor: i32,
    sidelock: bool,
    choice: i32,
}

impl Metadata {
    fn with_teams(self, teams: &HashMap<i32, Team>) -> Option<Match<'_>> {
        Some(Match {
            id: self.id,
            size: self.size,
            gov: teams.get(&self.gov)?,
            opp: teams.get(&self.opp)?,
            judges: self.judges,
            room: self.room,
            victor: self.victor,
            choice: self.choice,
            sidelock: self.sidelock,
        })
    }
}

pub async fn page(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(division): Path<i32>,
) -> Response {
    if !matches!(division, 0 | 1) {
        return crate::private((StatusCode::NOT_FOUND, "Division not found."));
    }
    let cache = app.cache_public_pages.then_some(app.public_cache.as_ref());
    public_cache::render(&app, actor, Page::Outrounds(division), async |db| {
        render(db, actor, division, cache).await
    })
    .await
}

async fn render(
    db: &mut MySqlConnection,
    actor: Actor,
    division: i32,
    cache: Option<&PublicCache>,
) -> Result<Response, sqlx::Error> {
    // Load outround + shell settings and shell flags in 1 round-trip.
    const PRELUDE_SQL: &str = "
        SELECT `key`, value, value_string FROM tab_tabsettings
        WHERE `key` IN (
            'var_teams_visible','nov_teams_visible','cur_round','debaters_public',
            'gov_opp_display','sidelock','choice','outround_pairing_mode','show_outs_bracket',
            'theme_color','pairing_released','judges_public','teams_public','motions_enabled',
            'publish_tab_cards_with_first_outround'
        ) ORDER BY id;
        SELECT EXISTS(SELECT 1 FROM tab_round),
          COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 0), -1),
          COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 1), -1),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug = 'team' AND display_type = 'ranking' AND is_enabled = TRUE),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug IN ('varsity','novice') AND display_type = 'ranking' AND is_enabled = TRUE),
          EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE display_type = 'ballot' AND is_enabled = TRUE);
    ";
    let mut setting_rows = Vec::with_capacity(16);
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
    let varsity = settings.integer("var_teams_visible", 256);
    let novice = settings.integer("nov_teams_visible", 256);
    let visible = if division == 0 { varsity } else { novice };
    let max_stage = if division == 0 {
        shell_flags.1
    } else {
        shell_flags.2
    };
    if max_stage < 0 || max_stage < visible {
        return Ok(access::found("/public/access-error/"));
    }

    let names = settings.flag("debaters_public", true);
    let current = settings.integer("cur_round", 1).saturating_sub(1);
    let show_outrounds_bracket = settings.flag("show_outs_bracket", true)
        && settings.integer("outround_pairing_mode", 0) != 1;
    let debater_query = if names {
        "SELECT m.team_id, d.name FROM tab_team_debaters m \
         JOIN tab_debater d ON d.id = m.debater_id ORDER BY m.team_id, d.name;"
    } else {
        "SELECT 0, '' WHERE 0;"
    };
    let revision_query = if show_outrounds_bracket && cache.is_some() {
        format!("SELECT {};", public_cache::BRACKET_REVISION)
    } else {
        "SELECT 0;".into()
    };
    let batch_sql = format!(
        "SELECT r.id, j.name, COALESCE(r.chair_id = j.id, FALSE)
             FROM tab_outround r JOIN tab_outround_judges x ON x.outround_id = r.id
             JOIN tab_judge j ON j.id = x.judge_id WHERE r.type_of_round = {division} AND r.num_teams >= {visible}
             ORDER BY j.name, j.id;
         SELECT r.id, r.num_teams, r.gov_team_id, r.opp_team_id, m.name, r.victor, r.sidelock, r.choice
             FROM tab_outround r LEFT JOIN tab_room m ON m.id = r.room_id
             WHERE r.type_of_round = {division} AND r.num_teams >= {visible} ORDER BY r.num_teams DESC, r.id;
         SELECT id, name FROM tab_team;
         {debater_query}
         SELECT seed, team_id FROM tab_breakingteam WHERE type_of_team = {division} ORDER BY id;
         {revision_query}
         SELECT DISTINCT round_number FROM tab_round WHERE round_number <= {current} ORDER BY round_number;"
    );

    type MatchRow = (i32, i32, i32, i32, Option<String>, i32, bool, i32);
    let mut panels: HashMap<i32, Vec<Judge>> = HashMap::new();
    let mut match_rows: Vec<MatchRow> = Vec::new();
    let mut teams: HashMap<i32, Team> = HashMap::with_capacity(200);
    let mut breaking_ids: Vec<(i32, i32)> = Vec::new();
    let mut revision: i64 = 0;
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
                    let (pairing, name, chair): (i32, String, bool) = FromRow::from_row(&row)?;
                    panels.entry(pairing).or_default().push(Judge {
                        name,
                        is_chair: chair,
                    });
                }
                1 => match_rows.push(FromRow::from_row(&row)?),
                2 => {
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
                3 => {
                    let (id, name): (i32, String) = FromRow::from_row(&row)?;
                    if let Some(team) = teams.get_mut(&id) {
                        if !team.debaters.is_empty() {
                            team.debaters.push_str(", ");
                        }
                        team.debaters.push_str(&name);
                    }
                }
                4 => breaking_ids.push(FromRow::from_row(&row)?),
                5 => revision = row.try_get(0)?,
                6 => nav_numbers.push(row.try_get(0)?),
                _ => {}
            }
        }
    }

    let metadata: Vec<Metadata> = match_rows
        .into_iter()
        .map(
            |(id, size, gov, opp, room, victor, sidelock, choice)| Metadata {
                id,
                size,
                gov,
                opp,
                room,
                victor,
                sidelock,
                choice,
                judges: panels.remove(&id).unwrap_or_default(),
            },
        )
        .collect();
    if metadata.is_empty() {
        return Ok(access::found("/public/access-error/"));
    }
    let breaking: Vec<_> = breaking_ids
        .into_iter()
        .filter_map(|(seed, id)| teams.get(&id).map(|team| (seed, team)))
        .collect();

    let matches: Vec<_> = metadata
        .into_iter()
        .filter_map(|row| row.with_teams(&teams))
        .collect();
    let mut by_stage: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut eliminated = HashSet::new();
    for row in &matches {
        by_stage.entry(row.size).or_default().push(row);
        let loser = match row.victor {
            1 | 3 => Some(row.opp.id),
            2 | 4 => Some(row.gov.id),
            _ => None,
        };
        eliminated.extend(loser);
    }
    let mut advancing_by_stage = Vec::new();
    let outround_pairings: Vec<_> = by_stage
        .into_iter()
        .rev()
        .map(|(size, matches)| {
            let present: HashSet<_> = matches
                .iter()
                .flat_map(|row| [row.gov.id, row.opp.id])
                .collect();
            // The public list must not move teams based on unreleased outcomes.
            let excluded: Vec<_> = breaking
                .iter()
                .map(|(_, team)| *team)
                .filter(|team| !present.contains(&team.id) && !eliminated.contains(&team.id))
                .collect();
            advancing_by_stage.push(excluded.iter().map(|team| team.id).collect::<Vec<_>>());
            let rounds: Vec<_> = matches.into_iter().map(Match::display).collect();
            let division_label = if division == 0 { 'V' } else { 'N' };
            context! {label => format!("[{division_label}] Ro{size}"), rounds, excluded}
        })
        .collect();
    let bracket_data_json = if show_outrounds_bracket {
        let seeded = breaking.into_iter().collect();
        if let Some(cache) = cache {
            // The embedded bracket has its own cache in Django. Keep outcome
            // changes warm for the same draw, even when the surrounding page
            // is re-rendered. Key public names and panels so stale data never
            // bypasses changes to their visibility.
            let matchups: Vec<_> = matches
                .iter()
                .map(|row| {
                    (
                        row.id,
                        row.size,
                        row.gov.id,
                        row.opp.id,
                        &row.room,
                        &row.judges,
                    )
                })
                .collect();
            let key =
                serde_json::to_string(&(division, revision, &seeded, matchups, advancing_by_stage))
                    .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
            cache.bracket_data(key, || bracket_display::data(&matches, &seeded))
        } else {
            bracket_display::data(&matches, &seeded)
        }
    } else {
        None
    };
    let label = if division == 0 {
        "Varsity Outrounds Pairings"
    } else {
        "Novice Outrounds Pairings"
    };
    let shell = legacy_html::shell_from_parts(
        db,
        actor,
        &format!("/public/outrounds/{division}/"),
        &settings,
        shell_flags,
    )
    .await?;
    let nav_var = shell_flags.1 >= 0 && shell_flags.1 >= varsity;
    let nav_nov = shell_flags.2 >= 0 && shell_flags.2 >= novice;
    let navigation = context! {
        pairing_round_numbers => nav_numbers,
        current_round_number => current,
        varsity_outrounds_available => nav_var,
        novice_outrounds_available => nav_nov,
    };
    Ok(legacy_html::render(
        "public/outround_pairing.html",
        shell,
        context! {
            label, outround_pairings, show_outrounds_bracket, bracket_data_json,
            debater_team_memberships_public => names,
            gov_opp_display => settings.flag("gov_opp_display", false),
            sidelock => settings.flag("sidelock", false), choice => settings.flag("choice", false),
            ..navigation,
        },
        StatusCode::OK,
    ))
}
