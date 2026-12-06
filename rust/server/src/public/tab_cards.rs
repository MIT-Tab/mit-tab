use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    future::poll_fn,
};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{Html, Response},
};
use bigdecimal::{BigDecimal, ToPrimitive};
use chrono::Utc;
use minijinja::{Value, context};
use mittab_tabulation::{
    ballots::{Ballot, Round, RoundFilter, ScoringPolicy, TeamAttendance},
    rankings::{Score, Stat},
    standings::{Speaker, Team, speaker_standings, team_standings},
};
use sqlx::{Either, FromRow, MySqlConnection, Row};

use crate::{
    App,
    auth::access::{self, PortalAccessError},
    auth::legacy_session::Actor,
    board::outrounds as board_outrounds,
    board::snapshot as board_snapshot,
    db::settings::Settings,
    db::tournament_data::TournamentData,
    http::cache::{self as public_cache, Page},
    private,
    public::rankings::write_django_hundredths,
    render::legacy_html,
    unavailable,
};

const PUBLIC: &str = "/public/tab-cards/";
const PRINT: &str = "/all_tab_cards/";

const SETTINGS: &[&str] = &[
    "cur_round",
    "tot_rounds",
    "lenient_late",
    "var_teams_visible",
    "nov_teams_visible",
    "speaker_rankings_use_single_adjusted",
    "publish_tab_cards_with_first_outround",
];

#[derive(Clone, Copy, Default)]
struct Points {
    speaks: f64,
    ranks: f64,
}

impl Points {
    fn add(self, other: Self) -> Self {
        Self {
            speaks: self.speaks + other.speaks,
            ranks: self.ranks + other.ranks,
        }
    }

    fn display_tuple(self) -> String {
        format!("({:?}, {:?})", self.speaks, self.ranks)
    }

    fn from_score(score: Score) -> Self {
        Self {
            speaks: score.get(Stat::Speaks),
            ranks: score.get(Stat::Ranks),
        }
    }

    fn board_context(self, has_scores: bool) -> Value {
        let number = |value| {
            if has_scores || value != 0.0 {
                format!("{value:?}")
            } else {
                "0".into()
            }
        };
        context! { speaks => number(self.speaks), ranks => number(self.ranks) }
    }
}

#[derive(Clone, Copy)]
enum ExactDecimal {
    /// Scaled by 10^scale (exact decimal arithmetic without heap allocation).
    Fixed { scaled: i128, scale: u8 },
    /// Fallback for exotic precision (> 18 decimal places).
    Float(f64),
}

impl Default for ExactDecimal {
    fn default() -> Self {
        Self::Fixed {
            scaled: 0,
            scale: 0,
        }
    }
}

impl ExactDecimal {
    fn parse(raw: &str) -> Result<Self, sqlx::Error> {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !trimmed.contains(['e', 'E']) {
            let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
                (true, r)
            } else if let Some(r) = trimmed.strip_prefix('+') {
                (false, r)
            } else {
                (false, trimmed)
            };
            let (whole, frac) = rest.split_once('.').unwrap_or((rest, ""));
            if whole.len() + frac.len() <= 18
                && frac.len() <= 18
                && !whole.is_empty()
                && whole.bytes().all(|b| b.is_ascii_digit())
                && frac.bytes().all(|b| b.is_ascii_digit())
            {
                let mut acc = 0i128;
                for &b in whole.as_bytes().iter().chain(frac.as_bytes()) {
                    acc = acc * 10 + i128::from(b - b'0');
                }
                return Ok(Self::Fixed {
                    scaled: if neg { -acc } else { acc },
                    scale: frac.len() as u8,
                });
            }
        }
        let bd = trimmed
            .parse::<BigDecimal>()
            .map_err(|_| sqlx::Error::Protocol("Invalid ballot score".into()))?;
        Ok(Self::Float(bd.to_f64().unwrap_or_default()))
    }

    fn to_f64(self) -> f64 {
        match self {
            Self::Fixed { scaled, scale } => {
                if scale == 0 {
                    scaled as f64
                } else {
                    (scaled as f64) / 10_f64.powi(i32::from(scale))
                }
            }
            Self::Float(v) => v,
        }
    }

    fn add_to_f64(self, other: Self) -> f64 {
        match (self, other) {
            (
                Self::Fixed {
                    scaled: a,
                    scale: sa,
                },
                Self::Fixed {
                    scaled: b,
                    scale: sb,
                },
            ) => {
                let scale = sa.max(sb);
                let a = a * 10_i128.pow(u32::from(scale - sa));
                let b = b * 10_i128.pow(u32::from(scale - sb));
                let sum = a + b;
                if scale == 0 {
                    sum as f64
                } else {
                    (sum as f64) / 10_f64.powi(i32::from(scale))
                }
            }
            (a, b) => a.to_f64() + b.to_f64(),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct BallotScore {
    speaks: ExactDecimal,
    ranks: ExactDecimal,
}

impl BallotScore {
    fn points(self) -> Points {
        Points {
            speaks: self.speaks.to_f64(),
            ranks: self.ranks.to_f64(),
        }
    }

    fn sum(self, other: Self) -> Points {
        Points {
            speaks: self.speaks.add_to_f64(other.speaks),
            ranks: self.ranks.add_to_f64(other.ranks),
        }
    }
}

struct Totals {
    members: HashMap<i32, Points>,
    teams: HashMap<i64, Score>,
}

async fn totals(db: &mut MySqlConnection, settings: &Settings) -> Result<Totals, sqlx::Error> {
    let policy = ScoringPolicy {
        current_round: settings.integer("cur_round", 1),
        lenient_late_through: settings.integer("lenient_late", 0),
    };
    let single_adjusted = settings.flag("speaker_rankings_use_single_adjusted", false);
    let (teams, speaker_scores) = TournamentData::load(db)
        .await?
        .team_and_speaker_scores(policy, single_adjusted)
        .map_err(|error| sqlx::Error::Protocol(error.into()))?;
    let members = speaker_scores
        .into_iter()
        .map(|(id, score)| (id, Points::from_score(score)))
        .collect();
    Ok(Totals { members, teams })
}

impl Totals {
    fn member(&self, id: i32) -> Points {
        self.members.get(&id).copied().unwrap_or_default()
    }

    fn team(&self, id: i32) -> Points {
        self.teams
            .get(&i64::from(id))
            .copied()
            .map(Points::from_score)
            .unwrap_or_default()
    }
}

struct Member {
    id: i32,
    name: String,
    status: i32,
}

async fn members(
    db: &mut MySqlConnection,
    chosen: Option<i32>,
) -> Result<HashMap<i32, Vec<Member>>, sqlx::Error> {
    let mut members = HashMap::<_, Vec<_>>::new();
    for (team, id, name, status) in sqlx::query_as::<_, (i32, i32, String, i32)>(
        "SELECT m.team_id, d.id, d.name, d.novice_status FROM tab_team_debaters m
         JOIN tab_debater d ON d.id = m.debater_id WHERE (? IS NULL OR m.team_id = ?)
         ORDER BY d.name, d.id",
    )
    .bind(chosen)
    .bind(chosen)
    .fetch_all(db)
    .await?
    {
        members
            .entry(team)
            .or_default()
            .push(Member { id, name, status });
    }
    Ok(members)
}

type ScoresBySpeaker = HashMap<(i32, i32), Vec<BallotScore>>;

async fn raw_scores(
    db: &mut MySqlConnection,
    chosen: Option<i32>,
) -> Result<ScoresBySpeaker, sqlx::Error> {
    let mut scores = HashMap::<_, Vec<_>>::new();
    for (round, id, speaks, ranks) in sqlx::query_as::<_, (i32, i32, String, String)>(
        "SELECT r.round_number, s.debater_id, CAST(s.speaks AS CHAR), CAST(s.ranks AS CHAR)
         FROM tab_roundstats s JOIN tab_round r ON r.id = s.round_id
         WHERE ? IS NULL OR EXISTS(SELECT 1 FROM tab_team_debaters m
                                  WHERE m.team_id = ? AND m.debater_id = s.debater_id)
         ORDER BY s.id",
    )
    .bind(chosen)
    .bind(chosen)
    .fetch_all(db)
    .await?
    {
        scores.entry((round, id)).or_default().push(BallotScore {
            speaks: ExactDecimal::parse(&speaks)?,
            ranks: ExactDecimal::parse(&ranks)?,
        });
    }
    Ok(scores)
}

struct Game {
    opponent: String,
    judges: String,
    government: bool,
    victor: i32,
}

async fn games(
    db: &mut MySqlConnection,
    chosen: Option<i32>,
) -> Result<HashMap<i32, BTreeMap<i32, Game>>, sqlx::Error> {
    let mut panels = HashMap::<i32, Vec<String>>::new();
    for (round, name) in sqlx::query_as::<_, (i32, String)>(
        "SELECT x.round_id, j.name FROM tab_round_judges x JOIN tab_round r ON r.id = x.round_id
         JOIN tab_judge j ON j.id = x.judge_id WHERE (? IS NULL OR ? IN (r.gov_team_id, r.opp_team_id))
         ORDER BY j.name, j.id",
    ).bind(chosen).bind(chosen).fetch_all(&mut *db).await? {
        panels.entry(round).or_default().push(name);
    }
    let mut result = HashMap::<i32, BTreeMap<i32, Game>>::new();
    for (id, number, gov, gname, opp, oname, victor) in sqlx::query_as::<_, (i32, i32, i32, String, i32, String, i32)>(
        "SELECT STRAIGHT_JOIN r.id, r.round_number, g.id, g.name, o.id, o.name, r.victor
         FROM tab_round r JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         WHERE r.round_number > 0 AND (? IS NULL OR ? IN (g.id, o.id)) ORDER BY r.id",
    ).bind(chosen).bind(chosen).fetch_all(db).await? {
        let judges = panels.remove(&id).unwrap_or_default().join(" - ");
        for (team, opponent, government) in [(gov, &oname, true), (opp, &gname, false)] {
            if chosen.is_some_and(|id| id != team) || !government && opp == gov {
                continue;
            }
            let games = result.entry(team).or_default();
            // The reference processes the government relation before the opposition relation.
            if government && games.get(&number).is_some_and(|game| !game.government) {
                continue;
            }
            games.insert(number, Game { opponent: opponent.clone(), judges: judges.clone(), government, victor });
        }
    }
    Ok(result)
}

fn outcome(victor: i32, government: bool) -> &'static str {
    match (victor, government) {
        (1, true) | (2, false) => "W",
        (2, true) | (1, false) => "L",
        (3, true) | (4, false) => "WF",
        (4, true) | (3, false) => "LF",
        (5, _) => "AD",
        (6, _) => "AW",
        _ => " ",
    }
}

fn ballot_pair<'a>(
    scores: &'a ScoresBySpeaker,
    round: i32,
    first: i32,
    second: i32,
    zero: &'a BallotScore,
) -> [&'a BallotScore; 2] {
    let scores = |id| scores.get(&(round, id)).map_or(&[][..], Vec::as_slice);
    match (scores(first), scores(second)) {
        ([first, ..], [second, ..]) | ([first, second, ..], []) | ([], [first, second, ..]) => {
            [first, second]
        }
        ([first], []) => [first, zero],
        ([], [second]) => [zero, second],
        ([], []) => [zero, zero],
    }
}

async fn numbers(
    db: &mut MySqlConnection,
    query: &'static str,
    team: i32,
) -> Result<Vec<i32>, sqlx::Error> {
    sqlx::query_scalar(query).bind(team).fetch_all(db).await
}

struct CardData {
    team_id: i32,
    team_name: String,
    debater_1: String,
    debater_2: String,
    debater_1_status: &'static str,
    debater_2_status: &'static str,
    round_stats: Vec<[String; 7]>,
    bye_round: Option<i32>,
    d1st: f64,
    d1rt: f64,
    d2st: f64,
    d2rt: f64,
    ts: f64,
    tr: f64,
}

impl CardData {
    fn to_value(&self) -> Value {
        context! {
            team => context! { pk => self.team_id },
            team_name => &self.team_name,
            debater_1 => &self.debater_1,
            debater_2 => &self.debater_2,
            debater_1_status => self.debater_1_status,
            debater_2_status => self.debater_2_status,
            round_stats => &self.round_stats,
            bye_round => self.bye_round,
            d1st => self.d1st,
            d1rt => self.d1rt,
            d2st => self.d2st,
            d2rt => self.d2rt,
            ts => self.ts,
            tr => self.tr,
        }
    }
}

async fn load_all_cards_with_settings(
    db: &mut MySqlConnection,
    settings_override: Option<&Settings>,
) -> Result<Vec<CardData>, sqlx::Error> {
    // Load every table needed for both tab cards AND team/speaker standings in ONE round-trip.
    const ALL_CARDS_WITH_SETTINGS_SQL: &str = "
        SELECT `key`, value, value_string FROM tab_tabsettings
        WHERE `key` IN (
            'cur_round','tot_rounds','lenient_late','var_teams_visible','nov_teams_visible',
            'speaker_rankings_use_single_adjusted','publish_tab_cards_with_first_outround'
        ) ORDER BY id;
        SELECT id, name, tiebreaker FROM tab_team ORDER BY id;
        SELECT id, name, novice_status, tiebreaker FROM tab_debater ORDER BY name, id;
        SELECT m.team_id, m.debater_id FROM tab_team_debaters m
            JOIN tab_debater d ON d.id = m.debater_id ORDER BY d.name, d.id;
        SELECT x.round_id, j.name FROM tab_round_judges x
            JOIN tab_judge j ON j.id = x.judge_id ORDER BY j.name, j.id;
        SELECT id, round_number, gov_team_id, opp_team_id, victor FROM tab_round ORDER BY id;
        SELECT s.round_id, s.debater_id, CAST(s.speaks AS CHAR), CAST(s.ranks AS CHAR)
            FROM tab_roundstats s ORDER BY s.id;
        SELECT bye_team_id, round_number FROM tab_bye ORDER BY id;
        SELECT no_show_team_id, round_number FROM tab_noshow ORDER BY id;
    ";
    const ALL_CARDS_ONLY_SQL: &str = "
        SELECT id, name, tiebreaker FROM tab_team ORDER BY id;
        SELECT id, name, novice_status, tiebreaker FROM tab_debater ORDER BY name, id;
        SELECT m.team_id, m.debater_id FROM tab_team_debaters m
            JOIN tab_debater d ON d.id = m.debater_id ORDER BY d.name, d.id;
        SELECT x.round_id, j.name FROM tab_round_judges x
            JOIN tab_judge j ON j.id = x.judge_id ORDER BY j.name, j.id;
        SELECT id, round_number, gov_team_id, opp_team_id, victor FROM tab_round ORDER BY id;
        SELECT s.round_id, s.debater_id, CAST(s.speaks AS CHAR), CAST(s.ranks AS CHAR)
            FROM tab_roundstats s ORDER BY s.id;
        SELECT bye_team_id, round_number FROM tab_bye ORDER BY id;
        SELECT no_show_team_id, round_number FROM tab_noshow ORDER BY id;
    ";

    let mut setting_rows = Vec::with_capacity(8);
    let mut team_rows: Vec<(i32, String, Option<i32>)> = Vec::with_capacity(200);
    let mut debater_rows: Vec<(i32, String, i32, Option<i32>)> = Vec::with_capacity(400);
    let mut membership_rows: Vec<(i32, i32)> = Vec::with_capacity(400);
    let mut panels: HashMap<i32, Vec<String>> = HashMap::with_capacity(400);
    let mut round_rows: Vec<(i32, i32, i32, i32, i32)> = Vec::with_capacity(400);
    let mut stat_rows: Vec<(i32, i32, ExactDecimal, ExactDecimal)> = Vec::with_capacity(1600);
    let mut byes_by_team: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut no_shows_by_team: HashMap<i32, Vec<i32>> = HashMap::new();

    {
        let (sql, mut set) = if settings_override.is_none() {
            (ALL_CARDS_WITH_SETTINGS_SQL, 0usize)
        } else {
            (ALL_CARDS_ONLY_SQL, 1usize)
        };
        let mut stream = sqlx::raw_sql(sql).fetch_many(&mut *db);
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item? else {
                set += 1;
                continue;
            };
            match set {
                0 => setting_rows.push(FromRow::from_row(&row)?),
                1 => team_rows.push(FromRow::from_row(&row)?),
                2 => debater_rows.push(FromRow::from_row(&row)?),
                3 => membership_rows.push(FromRow::from_row(&row)?),
                4 => {
                    let (round_id, name): (i32, String) = FromRow::from_row(&row)?;
                    panels.entry(round_id).or_default().push(name);
                }
                5 => round_rows.push(FromRow::from_row(&row)?),
                6 => {
                    let round_id: i32 = row.try_get(0)?;
                    let debater_id: i32 = row.try_get(1)?;
                    let speaks = ExactDecimal::parse(row.try_get(2)?)?;
                    let ranks = ExactDecimal::parse(row.try_get(3)?)?;
                    stat_rows.push((round_id, debater_id, speaks, ranks));
                }
                7 => {
                    let (team_id, round_num): (i32, i32) = FromRow::from_row(&row)?;
                    byes_by_team.entry(team_id).or_default().push(round_num);
                }
                8 => {
                    let (team_id, round_num): (i32, i32) = FromRow::from_row(&row)?;
                    no_shows_by_team.entry(team_id).or_default().push(round_num);
                }
                _ => {}
            }
        }
    }
    let loaded_settings = settings_override
        .is_none()
        .then(|| Settings::from_rows(setting_rows));
    let settings = settings_override
        .or(loaded_settings.as_ref())
        .expect("settings loaded");

    // Build speaker & team index maps
    let team_names: HashMap<i32, &str> = team_rows
        .iter()
        .map(|(id, name, _)| (*id, name.as_str()))
        .collect();
    let speaker_pos: HashMap<i32, usize> = debater_rows
        .iter()
        .enumerate()
        .map(|(idx, row)| (row.0, idx))
        .collect();
    let mut speaker_primary_team: Vec<Option<i64>> = vec![None; debater_rows.len()];
    let mut members_by_team: HashMap<i32, Vec<usize>> = HashMap::with_capacity(team_rows.len());
    for &(team_id, debater_id) in &membership_rows {
        if let Some(&pos) = speaker_pos.get(&debater_id) {
            let tid = i64::from(team_id);
            let slot = &mut speaker_primary_team[pos];
            *slot = Some(slot.map_or(tid, |other| other.min(tid)));
            members_by_team.entry(team_id).or_default().push(pos);
        }
    }

    // Build tabulation rounds AND per-team game maps in one pass
    let mut tab_rounds: Vec<Round> = Vec::with_capacity(round_rows.len());
    let mut round_pos: HashMap<i32, usize> = HashMap::with_capacity(round_rows.len());
    let mut round_num_by_id: HashMap<i32, i32> = HashMap::with_capacity(round_rows.len());
    let mut games_by_team: HashMap<i32, BTreeMap<i32, Game>> =
        HashMap::with_capacity(team_rows.len());

    for &(id, number, gov, opp, victor) in &round_rows {
        let outcome = crate::domain::Victor::from_db(victor).to_outcome();
        round_pos.insert(id, tab_rounds.len());
        round_num_by_id.insert(id, number);
        tab_rounds.push(Round {
            id: i64::from(id),
            number,
            government: i64::from(gov),
            opposition: i64::from(opp),
            outcome,
        });
        if number > 0 {
            let judges = panels.remove(&id).unwrap_or_default().join(" - ");
            let gname = team_names.get(&gov).copied().unwrap_or("");
            let oname = team_names.get(&opp).copied().unwrap_or("");
            for (team, opponent, government) in [(gov, oname, true), (opp, gname, false)] {
                if !government && opp == gov {
                    continue;
                }
                let games = games_by_team.entry(team).or_default();
                if government && games.get(&number).is_some_and(|game| !game.government) {
                    continue;
                }
                games.insert(
                    number,
                    Game {
                        opponent: opponent.to_owned(),
                        judges: judges.clone(),
                        government,
                        victor,
                    },
                );
            }
        }
    }

    // Build per-speaker ballot slices AND raw_scores map simultaneously
    let mut raw: ScoresBySpeaker = HashMap::with_capacity(stat_rows.len());
    let mut ballots_by_speaker: Vec<Vec<Ballot<'_>>> = vec![Vec::new(); debater_rows.len()];
    for &(round_id, debater_id, speaks, ranks) in &stat_rows {
        if let Some(&rnum) = round_num_by_id.get(&round_id) {
            raw.entry((rnum, debater_id))
                .or_default()
                .push(BallotScore { speaks, ranks });
        }
        if let (Some(&rpos), Some(&spos)) = (round_pos.get(&round_id), speaker_pos.get(&debater_id))
        {
            ballots_by_speaker[spos].push(Ballot {
                round: &tab_rounds[rpos],
                speaks: speaks.to_f64(),
                ranks: ranks.to_f64(),
            });
        }
    }

    // Compute team & speaker standings in memory (zero extra DB queries)
    let attendance: HashMap<i64, TeamAttendance<'_>> = team_rows
        .iter()
        .map(|(id, _, _)| {
            (
                i64::from(*id),
                TeamAttendance {
                    id: i64::from(*id),
                    byes: byes_by_team.get(id).map_or(&[], Vec::as_slice),
                    no_shows: no_shows_by_team.get(id).map_or(&[], Vec::as_slice),
                },
            )
        })
        .collect();
    let speakers_slice: Vec<Speaker<'_>> = debater_rows
        .iter()
        .enumerate()
        .map(|(idx, row)| Speaker {
            id: i64::from(row.0),
            team: speaker_primary_team[idx].and_then(|tid| attendance.get(&tid)),
            ballots: &ballots_by_speaker[idx],
            coin_flip: row.3,
        })
        .collect();
    let team_member_refs: Vec<Vec<&Speaker<'_>>> = team_rows
        .iter()
        .map(|(id, _, _)| {
            members_by_team
                .get(id)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|&idx| &speakers_slice[idx])
                .collect()
        })
        .collect();
    let tab_teams: Vec<Team<'_>> = team_rows
        .iter()
        .zip(&team_member_refs)
        .map(|((id, _, coin), spks)| Team {
            attendance: &attendance[&i64::from(*id)],
            speakers: spks,
            coin_flip: *coin,
        })
        .collect();

    let policy = ScoringPolicy {
        current_round: settings.integer("cur_round", 1),
        lenient_late_through: settings.integer("lenient_late", 0),
    };
    let single_adjusted = settings.flag("speaker_rankings_use_single_adjusted", false);
    let team_scores: HashMap<i64, Score> =
        team_standings(&tab_teams, &tab_rounds, policy, RoundFilter::default())
            .map_err(|_| sqlx::Error::Protocol("Could not calculate tournament standings.".into()))?
            .into_iter()
            .map(|row| (row.id, row.score))
            .collect();
    let speaker_scores: HashMap<i32, Points> =
        speaker_standings(&speakers_slice, policy, single_adjusted)
            .map_err(|_| sqlx::Error::Protocol("Could not calculate speaker standings.".into()))?
            .into_iter()
            .map(|row| (row.id as i32, Points::from_score(row.score)))
            .collect();
    let totals = Totals {
        members: speaker_scores,
        teams: team_scores,
    };

    let rounds = settings.integer("tot_rounds", 5).max(0);
    let completed = settings.integer("cur_round", 1).saturating_sub(1);
    let zero = BallotScore::default();
    let status = |novice: i32| if novice == 0 { "V" } else { "N" };

    let mut cards = Vec::with_capacity(team_rows.len());
    for (id, name, _) in team_rows {
        let Some(roster) = members_by_team.get(&id) else {
            continue;
        };
        let Some(&first_idx) = roster.first() else {
            continue;
        };
        let second_idx = roster.get(1).copied().unwrap_or(first_idx);
        let first = &debater_rows[first_idx];
        let second = &debater_rows[second_idx];

        let mut running: Option<Points> = None;
        let mut games = games_by_team.remove(&id).unwrap_or_default();
        let mut round_stats = Vec::with_capacity(rounds as usize);
        for number in 1..=rounds {
            let mut cells = std::array::from_fn::<_, 7, _>(|_| " ".to_owned());
            let round_points = games.remove(&number).map(|game| {
                let [a, b] = ballot_pair(&raw, number, first.0, second.0, &zero);
                cells[0] = if game.government { "G" } else { "O" }.into();
                cells[1] = outcome(game.victor, game.government).into();
                cells[2] = game.opponent;
                cells[3] = game.judges;
                cells[4] = a.points().display_tuple();
                cells[5] = b.points().display_tuple();
                a.sum(*b)
            });
            if number <= completed {
                if let Some(round) = round_points {
                    running = Some(running.map_or(round, |before| round.add(before)));
                }
                cells[6] = running.map_or_else(|| "(0, 0)".into(), Points::display_tuple);
            } else if let Some(round) = round_points {
                cells[6] = round.display_tuple();
            }
            round_stats.push(cells);
        }
        let bye_round = match byes_by_team.get(&id).map(Vec::as_slice) {
            Some([round]) => Some(*round),
            _ => None,
        };
        let first_totals = totals.member(first.0);
        let second_totals = totals.member(second.0);
        let team_totals = totals.team(id);
        cards.push(CardData {
            team_id: id,
            team_name: name,
            debater_1: first.1.clone(),
            debater_2: second.1.clone(),
            debater_1_status: status(first.2),
            debater_2_status: status(second.2),
            round_stats,
            bye_round,
            d1st: first_totals.speaks,
            d1rt: first_totals.ranks,
            d2st: second_totals.speaks,
            d2rt: second_totals.ranks,
            ts: team_totals.speaks,
            tr: team_totals.ranks,
        });
    }
    Ok(cards)
}

fn write_tab_card_table(out: &mut String, card: &CardData, print_view: bool) {
    out.push_str("<table class=\"tab-card table-bordered table\">\n");
    if !print_view {
        out.push_str("<caption class=\"sr-only\">Tab card for ");
        legacy_html::write_escaped_html(out, &card.team_name);
        out.push_str("</caption>");
    }
    out.push_str("\n<thead>\n<tr>\n    <th>R</th>\n    <th>G/O</th>\n    <th>W/L</th>\n    <th>Opponent</th>\n    <th>Judge</th>\n    <th>\n      ");
    legacy_html::write_escaped_html(out, &card.debater_1);
    out.push_str(" (");
    out.push_str(card.debater_1_status);
    out.push_str(")\n    </th>\n    <th>\n      ");
    legacy_html::write_escaped_html(out, &card.debater_2);
    out.push_str(" (");
    out.push_str(card.debater_2_status);
    out.push_str(")\n    </th>\n    <th>Total</th>\n</tr>\n</thead>\n<tbody>\n");
    for (idx, round_stat) in card.round_stats.iter().enumerate() {
        let round_num = (idx + 1) as i32;
        out.push_str("\n<tr>\n    <td>");
        let _ = write!(out, "{round_num}");
        out.push_str("</td>\n    ");
        if card.bye_round == Some(round_num) {
            out.push_str("\n    <td>BYE</td>\n    ");
        } else {
            out.push_str("\n    <td>");
            legacy_html::write_escaped_html(out, &round_stat[0]);
            out.push_str("</td>\n    ");
        }
        for cell in &round_stat[1..] {
            out.push_str("\n    <td>");
            legacy_html::write_escaped_html(out, cell);
            out.push_str("</td>");
        }
        out.push_str("\n</tr>\n");
    }
    out.push_str("\n<tr>\n    <td colspan=5>Tournament Totals:</td>\n    <td>(");
    write_django_hundredths(out, card.d1st);
    out.push(',');
    write_django_hundredths(out, card.d1rt);
    out.push_str(")</td>\n    <td>(");
    write_django_hundredths(out, card.d2st);
    out.push(',');
    write_django_hundredths(out, card.d2rt);
    out.push_str(")</td>\n    <td>(");
    write_django_hundredths(out, card.ts);
    out.push(',');
    write_django_hundredths(out, card.tr);
    out.push_str(")</td>\n</tr>\n</tbody>\n</table>\n");
}

fn render_all_tab_cards_html(cards: &[CardData]) -> String {
    let mut out = String::with_capacity(cards.len() * 1600 + 256);
    out.push_str("\n<head>\n  <link rel=\"stylesheet\" href=\"/static/css/tab-cards-print.css\">\n</head>\n\n");
    for (idx, card) in cards.iter().enumerate() {
        out.push_str("\n<h3>Team: ");
        legacy_html::write_escaped_html(&mut out, &card.team_name);
        out.push_str("</h3>\n<div class=\"printable ");
        if (idx + 1) % 2 == 0 {
            out.push_str("page_break_after");
        }
        out.push_str("\">\n  ");
        write_tab_card_table(&mut out, card, true);
        out.push_str("\n</div>\n");
    }
    out.push('\n');
    out
}

async fn load_all_cards_fast(
    db: &mut MySqlConnection,
    settings: &Settings,
) -> Result<Vec<CardData>, sqlx::Error> {
    load_all_cards_with_settings(db, Some(settings)).await
}

async fn cards(
    db: &mut MySqlConnection,
    settings: &Settings,
    chosen: Option<i32>,
) -> Result<Vec<Value>, sqlx::Error> {
    if chosen.is_none() {
        return Ok(load_all_cards_fast(db, settings)
            .await?
            .iter()
            .map(CardData::to_value)
            .collect());
    }
    let teams = sqlx::query_as::<_, (i32, String)>(
        "SELECT id, name FROM tab_team WHERE (? IS NULL OR id = ?) ORDER BY id",
    )
    .bind(chosen)
    .bind(chosen)
    .fetch_all(&mut *db)
    .await?;
    let mut members = members(db, chosen).await?;
    let mut games = games(db, chosen).await?;
    let totals = totals(db, settings).await?;
    let raw = raw_scores(db, chosen).await?;
    let mut byes = HashMap::<i32, Vec<i32>>::new();
    for (team, number) in sqlx::query_as::<_, (i32, i32)>(
        "SELECT bye_team_id, round_number FROM tab_bye WHERE (? IS NULL OR bye_team_id = ?) ORDER BY id",
    ).bind(chosen).bind(chosen).fetch_all(db).await? {
        byes.entry(team).or_default().push(number);
    }
    let rounds = settings.integer("tot_rounds", 5).max(0);
    let completed = settings.integer("cur_round", 1).saturating_sub(1);
    let zero = BallotScore::default();
    let status = |member: &Member| if member.status == 0 { "V" } else { "N" };
    Ok(teams.into_iter().filter_map(|(id, name)| {
        let roster = members.remove(&id)?;
        let first = roster.first()?;
        let second = roster.get(1).unwrap_or(first);
        let mut running: Option<Points> = None;
        let mut games = games.remove(&id).unwrap_or_default();
        let round_stats: Vec<_> = (1..=rounds).map(|number| {
            let mut cells = std::array::from_fn::<_, 7, _>(|_| " ".to_owned());
            let round_points = games.remove(&number).map(|game| {
                let [a, b] = ballot_pair(&raw, number, first.id, second.id, &zero);
                cells[0] = if game.government { "G" } else { "O" }.into();
                cells[1] = outcome(game.victor, game.government).into();
                cells[2] = game.opponent;
                cells[3] = game.judges;
                cells[4] = a.points().display_tuple();
                cells[5] = b.points().display_tuple();
                a.sum(*b)
            });
            if number <= completed {
                if let Some(round) = round_points {
                    running = Some(running.map_or(round, |before| round.add(before)));
                }
                cells[6] = running.map_or_else(|| "(0, 0)".into(), Points::display_tuple);
            } else if let Some(round) = round_points {
                cells[6] = round.display_tuple();
            }
            cells
        }).collect();
        let bye_round = match byes.get(&id).map(Vec::as_slice) {
            Some([round]) => Some(*round),
            _ => None,
        };
        let first_totals = totals.member(first.id);
        let second_totals = totals.member(second.id);
        let team_totals = totals.team(id);
        Some(context! {
            team => context! { pk => id }, team_name => name,
            debater_1 => &first.name, debater_2 => &second.name,
            debater_1_status => status(first), debater_2_status => status(second), round_stats, bye_round,
            d1st => first_totals.speaks, d1rt => first_totals.ranks, d2st => second_totals.speaks,
            d2rt => second_totals.ranks, ts => team_totals.speaks, tr => team_totals.ranks,
        })
    }).collect())
}

fn render_public_tab_cards_inner(cards: &[CardData]) -> String {
    if cards.is_empty() {
        return "\n  <p>No tab cards are available yet.</p>\n  ".into();
    }
    let mut out = String::with_capacity(cards.len() * 1700 + 256);
    for card in cards {
        out.push_str("\n  <section class=\"tab-cards__card\" aria-labelledby=\"team-");
        let _ = write!(out, "{}", card.team_id);
        out.push_str("\">\n    <h2 id=\"team-");
        let _ = write!(out, "{}", card.team_id);
        out.push_str("\">");
        legacy_html::write_escaped_html(&mut out, &card.team_name);
        out.push_str("</h2>\n    <div class=\"table-responsive\">\n      ");
        write_tab_card_table(&mut out, card, false);
        out.push_str("\n    </div>\n  </section>\n  ");
    }
    out
}

pub async fn public(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    match access::allowed_permission(&app, actor, "tab_settings.can_change").await {
        Ok(true) => return access::found(PRINT),
        Err(_) => return unavailable(),
        Ok(false) => {}
    }
    public_cache::render(&app, actor, Page::TabCards, async |db| {
        // Load all tab-card + shell settings and shell flags in 1 round-trip.
        const PRELUDE_SQL: &str = "
            SELECT `key`, value, value_string FROM tab_tabsettings
            WHERE `key` IN (
                'cur_round','tot_rounds','lenient_late','var_teams_visible','nov_teams_visible',
                'speaker_rankings_use_single_adjusted','publish_tab_cards_with_first_outround',
                'theme_color','pairing_released','judges_public','teams_public','motions_enabled'
            ) ORDER BY id;
            SELECT EXISTS(SELECT 1 FROM tab_round),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 0), -1),
              COALESCE((SELECT MAX(num_teams) FROM tab_outround WHERE type_of_round = 1), -1),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug = 'team' AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE slug IN ('varsity','novice') AND display_type = 'ranking' AND is_enabled = TRUE),
              EXISTS(SELECT 1 FROM tab_publicdisplaysetting WHERE display_type = 'ballot' AND is_enabled = TRUE);
        ";
        let mut setting_rows = Vec::with_capacity(14);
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
        let varsity = shell_flags.1 >= 0 && shell_flags.1 >= settings.integer("var_teams_visible", 256);
        let novice = shell_flags.2 >= 0 && shell_flags.2 >= settings.integer("nov_teams_visible", 256);
        if !(varsity || novice) || !settings.flag("publish_tab_cards_with_first_outround", true) {
            return Ok(access::found("/public/access-error/"));
        }
        let cards = load_all_cards_fast(db, &settings).await?;
        let cards_html = render_public_tab_cards_inner(&cards);
        let shell =
            legacy_html::shell_from_parts(db, actor, PUBLIC, &settings, shell_flags).await?;
        Ok(legacy_html::render("public/tab_cards.html", shell, context! { cards_html }, StatusCode::OK))
    }).await
}

pub async fn all(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    private_page(&app, actor, &headers, uri.path(), None).await
}

pub async fn single(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i32>,
) -> Response {
    private_page(&app, actor, &headers, uri.path(), Some(id)).await
}

async fn current_actor(
    db: &mut MySqlConnection,
    app: &App,
    original: Actor,
    headers: &HeaderMap,
    path: &str,
) -> Result<Actor, PortalAccessError> {
    let current = access::refreshed_user(db, app, original, headers).await?;
    let Actor::User {
        id,
        board,
        staff,
        superuser,
    } = current
    else {
        return Err(PortalAccessError::Denied);
    };
    if board {
        access::require_open_board(db, current).await?;
        return Ok(current);
    }
    if path.starts_with("/apda-board/") {
        return Err(PortalAccessError::Denied);
    }
    if superuser
        || !staff
            && access::user_permission(db, id, "tab_settings.can_change")
                .await
                .map_err(|_| PortalAccessError::Database)?
    {
        return Ok(current);
    }
    Err(PortalAccessError::Denied)
}

async fn private_page(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    path: &str,
    chosen: Option<i32>,
) -> Response {
    // Non-board superusers on /all_tab_cards/ were already authenticated by
    // staff_or_board middleware, so they can use a read-only pooled connection.
    if matches!(
        actor,
        Actor::User {
            board: false,
            superuser: true,
            ..
        }
    ) && !path.starts_with("/apda-board/")
    {
        let Ok(mut db) = app.db.acquire().await else {
            return unavailable();
        };
        return staff_page(&mut db, actor, path, chosen)
            .await
            .unwrap_or_else(|_| unavailable());
    }
    // Board access checks and data loads share one REPEATABLE READ transaction.
    let Ok(mut db) = app.db.begin().await else {
        return unavailable();
    };
    let actor = match current_actor(&mut db, app, actor, headers, path).await {
        Ok(actor) => actor,
        Err(error) => {
            drop(db);
            return error.response(app, headers).await;
        }
    };
    let result = async {
        let response = if matches!(actor, Actor::User { board: true, .. }) {
            board_page(&mut db, actor, path, chosen).await?
        } else {
            staff_page(&mut db, actor, path, chosen).await?
        };
        db.commit().await?;
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

async fn team_identity(db: &mut MySqlConnection, id: i32) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT name FROM tab_team WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
}

async fn not_found(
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

async fn staff_page(
    db: &mut MySqlConnection,
    actor: Actor,
    path: &str,
    chosen: Option<i32>,
) -> Result<Response, sqlx::Error> {
    if chosen.is_none() {
        let cards = load_all_cards_with_settings(db, None).await?;
        return Ok(private((
            StatusCode::OK,
            Html(render_all_tab_cards_html(&cards)),
        )));
    }
    let team = if let Some(id) = chosen {
        let Some(name) = team_identity(db, id).await? else {
            return not_found(db, actor, path).await;
        };
        Some(context! { id, display_backend => name })
    } else {
        None
    };
    let settings = Settings::load(db, SETTINGS).await?;
    let cards = cards(db, &settings, chosen).await?;
    let (template, shell) = if path.ends_with("/pretty/") {
        (
            "tab/pretty_tab_card.html",
            legacy_html::shell(db, actor, path).await?,
        )
    } else {
        ("tab/tab_card.html", context! {})
    };
    let card = cards.first();
    Ok(legacy_html::render(
        template,
        shell,
        context! { cards => &cards, card, team },
        StatusCode::OK,
    ))
}

async fn board_page(
    db: &mut MySqlConnection,
    actor: Actor,
    path: &str,
    chosen: Option<i32>,
) -> Result<Response, sqlx::Error> {
    let page = if let Some(id) = chosen {
        let Some(name) = team_identity(db, id).await? else {
            return not_found(db, actor, path).await;
        };
        let settings = Settings::load(db, SETTINGS).await?;
        let members = members(db, Some(id)).await?.remove(&id).unwrap_or_default();
        let totals = totals(db, &settings).await?;
        let completed = settings.integer("cur_round", 1).saturating_sub(1);
        let byes = numbers(
            db,
            "SELECT round_number FROM tab_bye WHERE bye_team_id = ? ORDER BY round_number",
            id,
        )
        .await?;
        let no_shows = numbers(
            db,
            "SELECT round_number FROM tab_noshow WHERE no_show_team_id = ? ORDER BY round_number",
            id,
        )
        .await?;
        // Django displays an empty sum as an integer and a sum of scores as a float.
        // Attendance follows each debater's first team, including shared roster members.
        let scored = sqlx::query_scalar::<_, i32>(
            "WITH members AS (
                 SELECT m.debater_id, MIN(m.team_id) AS first_team FROM tab_team_debaters m
                 WHERE m.debater_id IN (SELECT debater_id FROM tab_team_debaters WHERE team_id = ?)
                 GROUP BY m.debater_id
             )
             SELECT m.debater_id FROM members m
             WHERE EXISTS(SELECT 1 FROM tab_roundstats s JOIN tab_round r ON r.id = s.round_id
                          WHERE s.debater_id = m.debater_id AND r.round_number BETWEEN 1 AND ?)
                OR EXISTS(SELECT 1 FROM tab_bye b WHERE b.bye_team_id = m.first_team AND b.round_number BETWEEN 1 AND ?)
                OR EXISTS(SELECT 1 FROM tab_noshow n WHERE n.no_show_team_id = m.first_team AND n.round_number BETWEEN 1 AND ?)",
        ).bind(id).bind(completed).bind(completed).bind(completed).fetch_all(&mut *db).await?;
        let debaters: Vec<_> = members
            .iter()
            .map(|member| {
                context! {
                    name => &member.name, novice_status => member.status,
                    ..totals.member(member.id).board_context(scored.contains(&member.id))
                }
            })
            .collect();
        let mut pairings: Vec<_> = board_snapshot::capture_team(db, id)
            .await?
            .into_iter()
            .collect();
        pairings.sort_by_key(|(id, pairing)| (pairing.round_number, *id));
        let history = board_snapshot::histories(db, "round").await?;
        let pairings: Vec<_> = pairings.iter().map(|(id, snapshot)| {
            let scores: Vec<_> = snapshot.scores.iter().flatten()
                .filter(|score| members.iter().any(|member| member.id == score.debater))
                .map(|score| context! { name => &score.name, role => score.role.as_deref().unwrap_or("None"),
                    speaks => &score.speaks, ranks => &score.ranks }).collect();
            context! { round_number => snapshot.round_number, scores, ..board_outrounds::pairing(*id, snapshot, &history) }
        }).collect();
        context! { team => context! { id, name }, debaters, pairings, byes, no_shows,
        totals => totals.team(id).board_context(!scored.is_empty()) }
    } else {
        let teams: Vec<_> =
            sqlx::query_as::<_, (i32, String)>("SELECT id, name FROM tab_team ORDER BY name, id")
                .fetch_all(&mut *db)
                .await?
                .into_iter()
                .map(|(id, name)| context! { id, name })
                .collect();
        context! { teams }
    };
    let shell = legacy_html::shell(db, actor, path).await?;
    Ok(legacy_html::render(
        "apda_board/tab_cards.html",
        shell,
        page,
        StatusCode::OK,
    ))
}

pub async fn bundle(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let label = crate::backups::legacy_archive::tournament_slug(&headers);
    let exported_at = Utc::now().to_rfc3339();
    let Ok(mut db) = app.db.begin().await else {
        return unavailable();
    };
    if let Err(error) =
        current_actor(&mut db, &app, actor, &headers, "/archive/black_rod_bundle/").await
    {
        drop(db);
        return error.response(&app, &headers).await;
    }
    let result = async {
        let payload = crate::render::bundle::export(&mut db, label, &exported_at).await?;
        db.commit().await?;
        let attachment = HeaderValue::from_str(&format!(
            "attachment; filename={label}-black-rod-bundle.json"
        ))
        .expect("ASCII filename");
        Ok::<_, sqlx::Error>(private((
            [(header::CONTENT_DISPOSITION, attachment)],
            Json(payload),
        )))
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_decimal_matches_bigdecimal_for_scores_and_mixed_scales() {
        let cases = [
            ("27.5", "28.25"),
            ("26.000", "26.10"),
            ("-1.5", "2.75"),
            ("0", "0.00"),
            ("12345678901234567890.12345", "0.87655"),
        ];
        for (a_str, b_str) in cases {
            let ea = ExactDecimal::parse(a_str).unwrap();
            let eb = ExactDecimal::parse(b_str).unwrap();
            let ba: BigDecimal = a_str.parse().unwrap();
            let bb: BigDecimal = b_str.parse().unwrap();
            assert_eq!(ea.to_f64(), ba.to_f64().unwrap());
            assert_eq!(ea.add_to_f64(eb), (ba + bb).to_f64().unwrap());
        }
    }
}
