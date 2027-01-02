use std::{collections::HashMap, future::poll_fn};

use axum::{
    Extension, Form,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use minijinja::context;
use mittab_tabulation::{
    ballots::{RoundFilter, ScoringPolicy},
    legacy_random::LegacyRandom,
    rankings::{Score, Stat},
};
use serde::Serialize;
use sqlx::{Either, FromRow, MySqlConnection};

use crate::{
    App,
    auth::access,
    auth::legacy_session::Actor,
    auth::login,
    db::settings::Settings,
    db::tournament_data::TournamentData,
    http::cache::{self as public_cache, Page},
    public::speakers,
    render::legacy_html,
    staff::pairing::lock_round,
    staff::roster_notice as staff_roster_notice,
    unavailable,
};

const CONTROL: &str = "/rankings/public-control/";
const PUBLIC_ERROR: &str = "/public/access-error/";
const RANKINGS: [(&str, &str, u32); 3] = [
    ("team", "Team", 1000),
    ("varsity", "Varsity Speakers", 10),
    ("novice", "Novice Speakers", 10),
];

#[derive(Clone, Serialize)]
struct Display {
    slug: String,
    label: String,
    kind: &'static str,
    visible: bool,
    speaks: bool,
    ranks: bool,
    maximum: u32,
    round: Option<u32>,
}

async fn configured(db: &mut MySqlConnection, total: i32) -> Result<Vec<Display>, sqlx::Error> {
    type Row = (String, bool, bool, bool, u32, Option<u32>);
    let existing: HashMap<_, _> = sqlx::query_as::<_, Row>(
        "SELECT slug, is_enabled, include_speaks, include_ranks, max_visible, round_number
         FROM tab_publicdisplaysetting WHERE display_type IN ('ranking','ballot')",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|(slug, public, speaks, ranks, maximum, round)| {
        (slug, (public, speaks, ranks, maximum, round))
    })
    .collect();
    let mut choices: Vec<_> = RANKINGS
        .into_iter()
        .map(|(slug, label, limit)| {
            let (visible, speaks, ranks, maximum, round) = existing
                .get(slug)
                .copied()
                .unwrap_or((false, false, false, limit, None));
            Display {
                slug: slug.into(),
                label: label.into(),
                kind: "ranking",
                visible,
                speaks,
                ranks,
                maximum,
                round,
            }
        })
        .collect();
    for round in 1..=total {
        let slug = format!("ballot_round_{round}");
        let (visible, speaks, ranks, maximum, _) = existing
            .get(&slug)
            .copied()
            .unwrap_or((false, false, false, 0, None));
        choices.push(Display {
            slug,
            label: format!("Round {round} Ballots"),
            kind: "ballot",
            visible,
            speaks,
            ranks,
            maximum,
            round: Some(round as u32),
        });
    }
    Ok(choices)
}

pub async fn control(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let shell = legacy_html::shell(&mut db, actor, CONTROL).await?;
        let settings = Settings::load(&mut db, &["tot_rounds"]).await?;
        let tot_rounds = settings.integer("tot_rounds", 0);
        let display = configured(&mut db, tot_rounds).await?;
        let paired_rounds = sqlx::query_scalar::<_, i32>(
            "SELECT DISTINCT round_number FROM tab_round ORDER BY round_number",
        )
        .fetch_all(&mut *db)
        .await?;
        db.commit().await?;
        let Ok(csrf) = login::TemplateCsrf::new(&headers) else {
            return Ok(unavailable());
        };
        let (rankings, ballots) = display.split_at(RANKINGS.len());
        let ranking_settings: Vec<_> = rankings
            .iter()
            .map(|row| {
                context! {
                    slug => &row.slug,
                    label => &row.label,
                    public => row.visible,
                    include_speaks => row.speaks,
                    max_visible => row.maximum,
                    up_to_round => row.round.map(|value| value as i32),
                }
            })
            .collect();
        let ballot_settings: Vec<_> = ballots
            .iter()
            .map(|row| {
                context! {
                    round_number => row.round.unwrap_or(0),
                    visible => row.visible,
                    include_speaks => row.speaks,
                    include_ranks => row.ranks,
                }
            })
            .collect();
        let mut response = staff_roster_notice::render(
            &app,
            &headers,
            CONTROL,
            "rankings/public_rankings_control.html",
            shell,
            context! {
                csrf_input => csrf.input(),
                ranking_settings,
                ballot_settings,
                tot_rounds,
                paired_rounds,
            },
            StatusCode::OK,
        );
        csrf.set_cookie(&mut response, &headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

pub async fn update(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let value = |field: &str| form.get(field).map_or("", |value| value.trim());
    if !login::valid_csrf(&headers, value("csrfmiddlewaretoken")) {
        return crate::http::support::csrf_failed();
    }
    let result = async {
        let mut db = app.db.begin().await?;
        lock_round(&mut db).await?;
        let settings = Settings::load(&mut db, &["tot_rounds"]).await?;
        let mut choices = configured(&mut db, settings.integer("tot_rounds", 0)).await?;
        for row in &mut choices {
            if row.kind == "ranking" {
                row.visible = !value(&format!("{}_public", row.slug)).is_empty();
                row.speaks = !value(&format!("{}_include_speaks", row.slug)).is_empty();
                row.maximum = value(&format!("{}_max_visible", row.slug))
                    .parse::<i64>()
                    .ok()
                    .and_then(|value| u32::try_from(value.max(1)).ok())
                    .unwrap_or(row.maximum.max(1));
                row.round = Some(
                    value(&format!("{}_up_to_round", row.slug))
                        .parse()
                        .unwrap_or(row.round.unwrap_or(0)),
                );
            } else {
                let number = row.round.unwrap_or(0);
                row.visible = !value(&format!("round_{number}_visible")).is_empty();
                row.speaks = !value(&format!("round_{number}_include_speaks")).is_empty();
                row.ranks = !value(&format!("round_{number}_include_ranks")).is_empty();
            }
            sqlx::query(
                "INSERT INTO tab_publicdisplaysetting
                    (slug, label, display_type, is_enabled, include_speaks, include_ranks, max_visible, round_number)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) AS incoming
                 ON DUPLICATE KEY UPDATE is_enabled = incoming.is_enabled, include_speaks = incoming.include_speaks,
                     include_ranks = incoming.include_ranks, max_visible = incoming.max_visible, round_number = incoming.round_number",
            )
            .bind(&row.slug)
            .bind(&row.label)
            .bind(row.kind)
            .bind(row.visible)
            .bind(row.speaks)
            .bind(row.ranks)
            .bind(row.maximum)
            .bind(row.round)
            .execute(&mut *db)
            .await?;
        }
        db.commit().await?;
        for page in [
            Page::TeamRankings,
            Page::SpeakerRankings,
            Page::Ballots,
            Page::Home,
            Page::TabCards,
        ] {
            app.public_cache.evict(page);
        }
        Ok::<_, sqlx::Error>(staff_roster_notice::saved(
            &app,
            &headers,
            CONTROL,
            "Public rankings settings saved.",
        ))
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

#[derive(Serialize)]
struct RankedTeam {
    id: i64,
    display_backend: String,
}

#[derive(Serialize)]
struct TeamRanking {
    place: usize,
    team: RankedTeam,
    debaters: String,
    wins: i32,
    speaks: Option<String>,
    ranks: Option<String>,
}

pub fn policy(settings: &Settings) -> ScoringPolicy {
    ScoringPolicy {
        current_round: settings.integer("cur_round", 1),
        lenient_late_through: settings.integer("lenient_late", 0),
    }
}

pub(crate) fn write_django_hundredths(out: &mut String, value: f64) {
    use std::fmt::Write as _;
    let abs = value.abs();
    if abs.is_finite() && abs < 1e15 {
        // Fast path for normal tournament scores (0..10000): exact scaled integer
        // rounding matches Decimal.quantize(0.01, ROUND_HALF_UP) without float->string allocs.
        let scaled = abs * 100.0;
        let truncated = scaled.floor();
        let frac = scaled - truncated;
        // Only fall back near the exact half-way boundary where IEEE-754 binary
        // representation might differ from decimal string representation.
        if (frac - 0.5).abs() > 1e-7 {
            let total_cents = if frac >= 0.5 {
                truncated as u64 + 1
            } else {
                truncated as u64
            };
            let whole = total_cents / 100;
            let cents = total_cents % 100;
            if value < 0.0 && total_cents != 0 {
                out.push('-');
            }
            let _ = write!(out, "{whole}.{cents:02}");
            return;
        }
    }
    let digits = abs.to_string();
    let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
    let Ok(mut whole) = whole.parse::<u64>() else {
        let _ = write!(out, "{value:.2}");
        return;
    };
    let mut fraction = fraction.bytes().map(|digit| u64::from(digit - b'0'));
    let mut cents = fraction.next().unwrap_or(0) * 10 + fraction.next().unwrap_or(0);
    cents += u64::from(fraction.next().is_some_and(|digit| digit >= 5));
    whole += cents / 100;
    cents %= 100;
    if value < 0.0 && (whole != 0 || cents != 0) {
        out.push('-');
    }
    let _ = write!(out, "{whole}.{cents:02}");
}

pub(crate) fn django_hundredths(value: f64) -> String {
    let mut out = String::with_capacity(12);
    write_django_hundredths(&mut out, value);
    out
}

pub async fn teams(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    public_cache::render(&app, actor, Page::TeamRankings, async |db| {
        const PRELUDE_SQL: &str = "
            SELECT slug, is_enabled, include_speaks, include_ranks, max_visible, round_number
                FROM tab_publicdisplaysetting WHERE display_type IN ('ranking','ballot');
            SELECT `key`, value, value_string FROM tab_tabsettings
                WHERE `key` IN (
                    'cur_round','lenient_late','debaters_public',
                    'theme_color','pairing_released','judges_public','teams_public',
                    'motions_enabled','var_teams_visible','nov_teams_visible',
                    'publish_tab_cards_with_first_outround'
                ) ORDER BY id;
            SELECT EXISTS(SELECT 1 FROM tab_round),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 0), -1),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 1), -1),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug = 'team' AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug IN ('varsity','novice') AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE display_type = 'ballot' AND is_enabled = TRUE);
            SELECT t.id, t.name, d.name FROM tab_team t
              LEFT JOIN tab_team_debaters m ON m.team_id = t.id
              LEFT JOIN tab_debater d ON d.id = m.debater_id
              WHERE t.ranking_public = TRUE ORDER BY d.name, d.id;
        ";
        let mut display_rows: HashMap<String, (bool, bool, bool, u32, Option<u32>)> =
            HashMap::new();
        let mut setting_rows = Vec::with_capacity(12);
        let mut shell_flags: Option<legacy_html::ShellFlags> = None;
        let mut raw_metadata: Vec<(i32, String, Option<String>)> = Vec::with_capacity(400);
        {
            let mut stream = sqlx::raw_sql(PRELUDE_SQL).fetch_many(&mut *db);
            let mut set = 0usize;
            while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                let Either::Right(row) = item? else {
                    set += 1;
                    continue;
                };
                match set {
                    0 => {
                        let (slug, public, speaks, ranks, maximum, round): (
                            String,
                            bool,
                            bool,
                            bool,
                            u32,
                            Option<u32>,
                        ) = FromRow::from_row(&row)?;
                        display_rows.insert(slug, (public, speaks, ranks, maximum, round));
                    }
                    1 => setting_rows.push(FromRow::from_row(&row)?),
                    2 => shell_flags = Some(FromRow::from_row(&row)?),
                    3 => raw_metadata.push(FromRow::from_row(&row)?),
                    _ => {}
                }
            }
        }
        let (visible, speaks, _ranks, maximum, round) = display_rows
            .get("team")
            .copied()
            .unwrap_or((false, false, false, 1000, None));
        if !visible {
            return Ok(access::found(PUBLIC_ERROR));
        }
        let settings = Settings::from_rows(setting_rows);
        let shell_flags = shell_flags.unwrap_or((false, -1, -1, false, false, false));
        let debaters_public = settings.flag("debaters_public", true);
        let mut metadata: HashMap<_, (String, Vec<String>)> = HashMap::with_capacity(200);
        for (id, team, debater) in raw_metadata {
            let (_, debaters) = metadata
                .entry(i64::from(id))
                .or_insert_with(|| (team, Vec::new()));
            if debaters_public && let Some(debater) = debater {
                debaters.push(debater);
            }
        }
        let tournament = TournamentData::load(db).await?;

        let standings = tournament
            .scores(
                policy(&settings),
                RoundFilter {
                    exclude: None,
                    through: Some(i32::try_from(round.unwrap_or(0)).unwrap_or(i32::MAX)),
                },
            )
            .map_err(|message| sqlx::Error::Protocol(message.into()))?;
        let mut rows: Vec<_> = standings
            .into_iter()
            .filter_map(|standing| {
                let (name, debaters) = metadata.remove(&standing.id)?;
                Some(TeamRanking {
                    place: 0,
                    team: RankedTeam {
                        id: standing.id,
                        display_backend: name,
                    },
                    debaters: debaters.join(", "),
                    wins: standing.score.get(Stat::Wins) as i32,
                    speaks: speaks.then(|| django_hundredths(standing.score.get(Stat::Speaks))),
                    ranks: speaks.then(|| django_hundredths(standing.score.get(Stat::Ranks))),
                })
            })
            .collect();
        if speaks {
            for (index, row) in rows.iter_mut().enumerate() {
                row.place = index + 1;
            }
        } else {
            let mut rng = LegacyRandom::seeded(0xC0FFEE);
            let mut place = 1;
            for bracket in rows.chunk_by_mut(|a, b| a.wins == b.wins) {
                rng.shuffle(bracket);
                for row in bracket.iter_mut() {
                    row.place = place;
                }
                place += bracket.len();
            }
        }
        rows.truncate(maximum as usize);
        let shell = legacy_html::shell_from_parts(
            db,
            actor,
            "/public/team-rankings/",
            &settings,
            shell_flags,
        )
        .await?;
        Ok(legacy_html::render(
            "public/public_team_results.html",
            shell,
            context! {
                title => "Team Rankings",
                public_team_rows => rows,
                show_scores => speaks,
            },
            StatusCode::OK,
        ))
    })
    .await
}

#[derive(Serialize)]
struct SpeakerColumn {
    label: &'static str,
    speaks: String,
    ranks: String,
}

fn speaker_columns(score: Score, adjusted: bool) -> Vec<SpeakerColumn> {
    let mut groups = [
        ("Unadjusted", Stat::Speaks, Stat::Ranks),
        (
            "Single adjusted",
            Stat::SingleAdjustedSpeaks,
            Stat::SingleAdjustedRanks,
        ),
    ];
    if adjusted {
        groups.swap(0, 1);
    }
    groups
        .into_iter()
        .map(|(label, speaks, ranks)| SpeakerColumn {
            label,
            speaks: django_hundredths(score.get(speaks)),
            ranks: django_hundredths(score.get(ranks)),
        })
        .collect()
}

pub async fn speaker_page(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    public_cache::render(&app, actor, Page::SpeakerRankings, async |db| {
        const PRELUDE_SQL: &str = "
            SELECT slug, is_enabled, include_speaks, include_ranks, max_visible, round_number
                FROM tab_publicdisplaysetting WHERE display_type IN ('ranking','ballot');
            SELECT `key`, value, value_string FROM tab_tabsettings
                WHERE `key` IN (
                    'cur_round','tot_rounds','lenient_late','var_teams_visible','nov_teams_visible',
                    'speaker_rankings_use_single_adjusted',
                    'theme_color','pairing_released','judges_public','teams_public',
                    'motions_enabled','publish_tab_cards_with_first_outround'
                ) ORDER BY id;
            SELECT EXISTS(SELECT 1 FROM tab_round),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 0), -1),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 1), -1),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug = 'team' AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug IN ('varsity','novice') AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE display_type = 'ballot' AND is_enabled = TRUE);
            SELECT d.id, d.name, t.name FROM tab_debater d
             LEFT JOIN (SELECT debater_id, MIN(team_id) AS team_id FROM tab_team_debaters GROUP BY debater_id) m
               ON m.debater_id = d.id
             LEFT JOIN tab_team t ON t.id = m.team_id
             WHERE t.ranking_public IS NOT FALSE;
        ";
        let mut display_rows: HashMap<String, (bool, bool, bool, u32, Option<u32>)> =
            HashMap::new();
        let mut setting_rows = Vec::with_capacity(14);
        let mut shell_flags: Option<legacy_html::ShellFlags> = None;
        let mut names: HashMap<i32, (String, Option<String>)> = HashMap::with_capacity(400);
        {
            let mut stream = sqlx::raw_sql(PRELUDE_SQL).fetch_many(&mut *db);
            let mut set = 0usize;
            while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                let Either::Right(row) = item? else {
                    set += 1;
                    continue;
                };
                match set {
                    0 => {
                        let (slug, public, speaks, ranks, maximum, round): (
                            String,
                            bool,
                            bool,
                            bool,
                            u32,
                            Option<u32>,
                        ) = FromRow::from_row(&row)?;
                        display_rows.insert(slug, (public, speaks, ranks, maximum, round));
                    }
                    1 => setting_rows.push(FromRow::from_row(&row)?),
                    2 => shell_flags = Some(FromRow::from_row(&row)?),
                    3 => {
                        let (id, name, team): (i32, String, Option<String>) =
                            FromRow::from_row(&row)?;
                        names.insert(id, (name, team));
                    }
                    _ => {}
                }
            }
        }
        let display: Vec<Display> = RANKINGS[1..]
            .iter()
            .map(|&(slug, label, limit)| {
                let (visible, speaks, ranks, maximum, round) = display_rows
                    .get(slug)
                    .copied()
                    .unwrap_or((false, false, false, limit, None));
                Display {
                    slug: slug.into(),
                    label: label.into(),
                    kind: "ranking",
                    visible,
                    speaks,
                    ranks,
                    maximum,
                    round,
                }
            })
            .collect();
        if !display.iter().any(|config| config.visible) {
            return Ok(access::found(PUBLIC_ERROR));
        }
        let settings = Settings::from_rows(setting_rows);
        let shell_flags = shell_flags.unwrap_or((false, -1, -1, false, false, false));
        let ordered = speakers::ordered_speaker_rows(db, &settings).await?;
        let adjusted = settings.flag("speaker_rankings_use_single_adjusted", false);
        let sections: Vec<_> = display
            .iter()
            .enumerate()
            .map(|(division, config)| {
                let rows = ordered
                    .iter()
                    .filter(|row| row.debater.novice_status == division as i32)
                    .filter(|row| names.contains_key(&row.debater.id))
                    .take(config.maximum as usize)
                    .enumerate()
                    .map(|(index, row)| {
                        let (name, team) = &names[&row.debater.id];
                        let score_columns = if config.speaks {
                            speaker_columns(row.score, adjusted)
                        } else {
                            Vec::new()
                        };
                        context! {
                            place => index + 1,
                            debater => context! { display => name },
                            team => context! { display_backend => team },
                            score_columns,
                        }
                    })
                    .collect::<Vec<_>>();
                let empty_message = if division == 0 {
                    "No varsity speakers are available yet."
                } else {
                    "No novice speakers are available yet."
                };
                context! {
                    title => &config.label,
                    show => config.visible,
                    show_scores => config.speaks,
                    rows, empty_message,
                }
            })
            .collect();
        let shell = legacy_html::shell_from_parts(
            db,
            actor,
            "/public/speaker-rankings/",
            &settings,
            shell_flags,
        )
        .await?;
        Ok(legacy_html::render(
            "public/public_speaker_rankings.html",
            shell,
            context! { speaker_sections => sections },
            StatusCode::OK,
        ))
    })
    .await
}

#[derive(Serialize)]
struct PublicBallot {
    round_number: u32,
    winner_name: String,
    winner_side: &'static str,
    sides: [BallotSide; 2],
}

#[derive(Serialize)]
struct BallotSide {
    label: &'static str,
    team_name: String,
    is_winner: bool,
    debaters: Vec<BallotSpeaker>,
}

#[derive(Serialize)]
struct BallotSpeaker {
    name: String,
    speaks: Option<String>,
    ranks: Option<String>,
}

#[derive(Serialize)]
struct RoundBallots {
    round_number: u32,
    include_speaks: bool,
    include_ranks: bool,
    ballots: Vec<PublicBallot>,
}

async fn ballots_for(
    db: &mut MySqlConnection,
    config: &Display,
) -> Result<RoundBallots, sqlx::Error> {
    let number = config.round.unwrap_or(0);
    let rows = sqlx::query_as::<_, (i32, i32, String, i32, String, i32)>(
        "SELECT STRAIGHT_JOIN r.id, g.id, g.name, o.id, o.name, r.victor FROM tab_round r
         JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         WHERE r.round_number = ? AND r.victor IN (1,2,3,4) AND g.ranking_public AND o.ranking_public
         ORDER BY g.name, o.name, r.id",
    ).bind(number).fetch_all(&mut *db).await?;
    let mut scores: HashMap<(i32, bool), Vec<BallotSpeaker>> = HashMap::new();
    type Row = (i32, bool, String, Option<String>, Option<String>);
    for (id, govt, name, speaks, ranks) in sqlx::query_as::<_, Row>(
        "SELECT STRAIGHT_JOIN r.id, m.team_id = r.gov_team_id, d.name,
                IF(?, CAST(s.speaks AS CHAR), NULL), IF(?, CAST(s.ranks AS CHAR), NULL)
         FROM tab_round r JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         JOIN tab_team_debaters m ON m.team_id IN (g.id, o.id) JOIN tab_debater d ON d.id = m.debater_id
         LEFT JOIN tab_roundstats s ON s.id = (
             SELECT MAX(stat.id) FROM tab_roundstats stat WHERE stat.round_id = r.id AND stat.debater_id = d.id)
         WHERE r.round_number = ? AND r.victor IN (1,2,3,4) AND g.ranking_public AND o.ranking_public
         ORDER BY r.id, m.team_id = r.gov_team_id DESC, d.name, d.id",
    ).bind(config.speaks).bind(config.ranks).bind(number).fetch_all(db).await? {
        let format_score = |score: Option<String>| {
            score.and_then(|value| value.parse::<f64>().ok()).map(django_hundredths)
        };
        scores.entry((id, govt)).or_default().push(BallotSpeaker {
            name,
            speaks: format_score(speaks),
            ranks: format_score(ranks),
        });
    }
    let ballots = rows
        .into_iter()
        .map(|(id, _, gov, _, opp, victor)| {
            let gov_wins = victor % 2 == 1;
            PublicBallot {
                round_number: number,
                winner_name: if gov_wins { gov.clone() } else { opp.clone() },
                winner_side: if gov_wins { "Gov" } else { "Opp" },
                sides: [
                    BallotSide {
                        label: "Gov",
                        team_name: gov,
                        is_winner: gov_wins,
                        debaters: scores.remove(&(id, true)).unwrap_or_default(),
                    },
                    BallotSide {
                        label: "Opp",
                        team_name: opp,
                        is_winner: !gov_wins,
                        debaters: scores.remove(&(id, false)).unwrap_or_default(),
                    },
                ],
            }
        })
        .collect();
    Ok(RoundBallots {
        round_number: number,
        include_speaks: config.speaks,
        include_ranks: config.ranks,
        ballots,
    })
}

pub async fn ballots(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    public_cache::render(&app, actor, Page::Ballots, async |db| {
        let settings = Settings::load(db, &["tot_rounds"]).await?;
        let display = configured(db, settings.integer("tot_rounds", 0)).await?;
        let mut rounds = Vec::new();
        for config in display
            .iter()
            .rev()
            .filter(|config| config.kind == "ballot" && config.visible)
        {
            rounds.push(ballots_for(db, config).await?);
        }
        if rounds.is_empty() {
            return Ok(access::found(PUBLIC_ERROR));
        }
        let shell = legacy_html::shell(db, actor, "/public/ballots/").await?;
        Ok(legacy_html::render(
            "public/public_ballots.html",
            shell,
            context! { round_results => rounds },
            StatusCode::OK,
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn django_hundredths_rounds_half_up_and_handles_edges() {
        let cases = [
            (0.0, "0.00"),
            (-0.0, "0.00"),
            (-0.004, "0.00"),
            (27.5, "27.50"),
            (27.255, "27.26"),
            (27.245, "27.25"),
            (132.995, "133.00"),
            (-2.345, "-2.35"),
            (100.0 / 3.0, "33.33"),
            (200.0 / 3.0, "66.67"),
        ];
        for (value, expected) in cases {
            assert_eq!(django_hundredths(value), expected, "value={value}");
        }
    }
}
