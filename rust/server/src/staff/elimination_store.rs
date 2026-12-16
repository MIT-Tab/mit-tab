use std::collections::{BTreeMap, BTreeSet};

use axum::http::HeaderMap;
use mittab_tabulation::outrounds::{self, Seed, SeedBasis};
use serde::Serialize;
use serde_json::json;
use sqlx::{MySql, MySqlConnection, QueryBuilder};

use crate::{
    App,
    auth::access,
    auth::legacy_session::Actor,
    board::BoardError,
    board::outrounds as board_outrounds,
    board::snapshot::{self as board_snapshot, Pairings, Snapshot},
    db::entity_store,
    db::settings::{self, SettingValue, Settings},
    public::publication,
    staff::pairing::lock_round,
};

pub const SETTINGS: &[&str] = &[
    "cur_round",
    "tot_rounds",
    "lenient_late",
    "var_teams_to_break",
    "nov_teams_to_break",
    "sidelock",
    "outround_pairing_mode",
    "challenge_seed_basis",
    "var_teams_visible",
    "nov_teams_visible",
    "var_outrounds_public",
    "nov_outrounds_public",
    "var_panel_size",
    "nov_panel_size",
    "choice",
];
pub const VISIBILITY: [&str; 2] = ["var_teams_visible", "nov_teams_visible"];
pub const CONFIRM_REPLACEMENT: &str = "Confirm replacement of the existing elimination rounds.";
const PAIRING_PUBLIC: [&str; 2] = ["var_outrounds_public", "nov_outrounds_public"];

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    Assignment(String),
    Denied,
    Missing,
    Database,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        crate::http::support::log_internal_error("staff_elimination_store", &error);
        Self::Database
    }
}

impl From<BoardError> for Error {
    fn from(error: BoardError) -> Self {
        match error {
            BoardError::Conflict(message) => Self::Invalid(message),
            BoardError::Missing => Self::Missing,
            BoardError::Denied => Self::Denied,
            BoardError::Closed | BoardError::Storage => Self::Database,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub struct Stage {
    pub division: i32,
    pub size: i32,
}

impl Stage {
    pub fn new(division: i32, size: i32) -> Option<Self> {
        (matches!(division, 0 | 1) && (2..=512).contains(&size) && (size as u32).is_power_of_two())
            .then_some(Self { division, size })
    }

    pub fn division_name(self) -> &'static str {
        if self.division == 0 {
            "Varsity"
        } else {
            "Novice"
        }
    }

    pub fn label(self) -> String {
        format!(
            "[{}] Ro{}",
            if self.division == 0 { "V" } else { "N" },
            self.size
        )
    }

    pub fn url(self) -> String {
        format!("/outround_pairing/{}/{}", self.division, self.size)
    }

    pub fn matches(self, pairing: &Snapshot) -> bool {
        pairing.division == Some(self.division) && pairing.num_teams == Some(self.size)
    }
}

pub fn break_sizes(settings: &Settings) -> [i32; 2] {
    [
        settings.integer("var_teams_to_break", 8),
        settings.integer("nov_teams_to_break", 4),
    ]
}

pub fn stage_size(teams: i32) -> Option<i32> {
    (2..=256)
        .contains(&teams)
        .then(|| (teams as u32).next_power_of_two() as i32)
}

async fn readiness(
    db: &mut MySqlConnection,
    settings: &Settings,
) -> Result<Vec<&'static str>, sqlx::Error> {
    let [varsity, novice] = break_sizes(settings);
    let mut problems = Vec::new();
    if [varsity, novice]
        .into_iter()
        .any(|size| !(0..=256).contains(&size))
        || varsity.max(novice) < 2
    {
        problems.push("Configure a varsity or novice break with at least two teams.");
    }
    let total = settings.integer("tot_rounds", 5);
    let current = settings.integer("cur_round", 1);
    if current <= total {
        problems.push("Pair the final preliminary round before breaking teams.");
    }
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tab_round WHERE round_number BETWEEN 1 AND ? AND victor = 0)",
    )
    .bind(total)
    .fetch_one(&mut *db)
    .await?;
    if pending {
        problems.push("Enter all preliminary outcomes before breaking teams.");
    }
    let attendance: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM tab_round d JOIN tab_bye b ON b.round_number = d.round_number
             AND b.bye_team_id IN (d.gov_team_id, d.opp_team_id)
            UNION ALL
            SELECT 1 FROM tab_round d JOIN tab_noshow n ON n.round_number = d.round_number
             AND n.no_show_team_id IN (d.gov_team_id, d.opp_team_id)
        )",
    )
    .fetch_one(db)
    .await?;
    if attendance {
        problems.push("Resolve teams that debated a round while marked absent or on a bye.");
    }
    Ok(problems)
}

pub async fn break_revision(
    db: &mut MySqlConnection,
    pairings: &BTreeMap<i32, Snapshot>,
    settings: &Settings,
) -> Result<Option<String>, sqlx::Error> {
    let seeds = sqlx::query_as::<_, (i32, i32, i32, i32, i32)>(
        "SELECT id, team_id, type_of_team, seed, effective_seed FROM tab_breakingteam ORDER BY id",
    )
    .fetch_all(&mut *db)
    .await?;
    let challenges = sqlx::query_as::<_, (i32, i32, i32, i32, i32)>(
        "SELECT id, type_of_round, num_teams, challenger_id, challenged_id FROM tab_outroundchallenge ORDER BY id",
    ).fetch_all(db).await?;
    if pairings.is_empty() && seeds.is_empty() && challenges.is_empty() {
        return Ok(None);
    }
    let policy: Vec<_> = SETTINGS
        .iter()
        .map(|key| settings.string(key, ""))
        .collect();
    let snapshot = serde_json::to_vec(&(pairings, seeds, challenges, policy))
        .expect("serializable break snapshot");
    Ok(Some(hex::encode(aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        &snapshot,
    ))))
}

pub(crate) async fn staff_actor(
    db: &mut MySqlConnection,
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
) -> Result<i32, Error> {
    match access::settings_actor(db, app, actor, headers).await {
        Ok(Actor::User { id, .. }) => Ok(id),
        Err(access::PortalAccessError::Database) => Err(Error::Database),
        _ => Err(Error::Denied),
    }
}

pub async fn break_tournament(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    confirmation: Option<&str>,
) -> Result<(), Error> {
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    let user = staff_actor(&mut db, app, actor, headers).await?;
    let settings = Settings::load(&mut db, SETTINGS).await?;
    if let Some(problem) = readiness(&mut db, &settings).await?.first() {
        return Err(Error::Invalid(problem));
    }
    let before = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    let replacement = break_revision(&mut db, &before, &settings).await?;
    if replacement.as_deref() != confirmation {
        return Err(Error::Invalid(if replacement.is_some() {
            CONFIRM_REPLACEMENT
        } else {
            "The elimination rounds changed. Reload this page before breaking teams."
        }));
    }
    let round = settings.integer("cur_round", 1).to_string();
    let backup = app
        .backups
        .start_named(&mut db, format!("Before the Break Round {round}"), 6, round)
        .await
        .map_err(Error::Invalid)?;
    publication::refresh_placements(&mut db, &settings).await?;
    let existing: Vec<_> = before.keys().copied().collect();
    entity_store::delete_outrounds(&mut db, &existing).await?;
    sqlx::query("DELETE FROM tab_outroundchallenge")
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM tab_breakingteam")
        .execute(&mut *db)
        .await?;
    board_outrounds::seed_break(&mut db, user, &settings, false).await?;
    for division in 0..=1 {
        let stage = eligible(&mut db, division, &BTreeMap::new()).await?;
        let Some(size) = stage_size(stage.len() as i32) else {
            continue;
        };
        let choices = challenge_state(&mut db, &settings, division, size, stage).await?;
        if !choices.enabled {
            create_stage(&mut db, user, &settings, choices).await?;
        }
    }
    let after = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    board_snapshot::audit_pairings(&mut db, &before, &after, user, "staff break").await?;
    let published = backup.finish().await.map_err(Error::Invalid)?;
    db.commit().await?;
    published.keep();
    Ok(())
}

#[derive(Clone, Serialize)]
pub struct Entry {
    pub id: i32,
    pub team: i32,
    pub name: String,
    pub seed: i32,
    pub effective: i32,
}

pub async fn eligible(
    db: &mut MySqlConnection,
    division: i32,
    previous: &BTreeMap<i32, Snapshot>,
) -> Result<Vec<Entry>, sqlx::Error> {
    let lost: BTreeSet<_> = previous
        .values()
        .filter(|snapshot| snapshot.division == Some(division))
        .filter_map(|snapshot| winner_loser(snapshot).map(|(_, loser)| loser))
        .collect();
    Ok(sqlx::query_as::<_, (i32, i32, String, i32, i32)>(
        "SELECT b.id, b.team_id, t.name, b.seed, b.effective_seed FROM tab_breakingteam b
         JOIN tab_team t ON t.id = b.team_id WHERE b.type_of_team = ? ORDER BY b.seed, t.id",
    )
    .bind(division)
    .fetch_all(db)
    .await?
    .into_iter()
    .filter(|(_, team, ..)| !lost.contains(team))
    .map(|(id, team, name, seed, effective)| Entry {
        id,
        team,
        name,
        seed,
        effective,
    })
    .collect())
}

fn winner_loser(snapshot: &Snapshot) -> Option<(i32, i32)> {
    let gov = snapshot.gov_team.as_ref()?.id;
    let opp = snapshot.opp_team.as_ref()?.id;
    match snapshot.victor? {
        1 | 3 => Some((gov, opp)),
        2 | 4 => Some((opp, gov)),
        _ => None,
    }
}

pub struct ChallengeState {
    pub stage: Stage,
    pub enabled: bool,
    pub entries: Vec<Entry>,
    pub picks: BTreeMap<i32, i32>,
    pub generation: i32,
    basis: SeedBasis,
    once: bool,
}

impl ChallengeState {
    pub fn display_seed(&self, entry: &Entry) -> i32 {
        if self.basis == SeedBasis::Original {
            entry.seed
        } else {
            entry.effective
        }
    }

    pub fn uses_original_seeds(&self) -> bool {
        self.basis == SeedBasis::Original
    }
}

pub fn generation_key(division: i32) -> String {
    format!("challenge_pick_generation_{division}")
}

pub fn generation_is_current(settings: &Settings, key: &str, generation: i32) -> bool {
    settings.value(key).unwrap_or(SettingValue::Number(0)) == SettingValue::Number(generation)
}

#[derive(Serialize)]
pub struct ChallengeAdminState {
    pub generations: [i32; 2],
    stored_generations: [serde_json::Value; 2],
    stale_picks: Vec<(i32, i32, i32, i32, i32)>,
}

pub async fn challenge_admin_state(
    db: &mut MySqlConnection,
    lock: bool,
) -> Result<ChallengeAdminState, sqlx::Error> {
    let query = if lock {
        "SELECT id, type_of_team FROM tab_breakingteam WHERE type_of_team IN (0, 1) ORDER BY id FOR UPDATE"
    } else {
        "SELECT id, type_of_team FROM tab_breakingteam WHERE type_of_team IN (0, 1) ORDER BY id"
    };
    let rows = sqlx::query_as::<_, (i32, i32)>(query)
        .fetch_all(&mut *db)
        .await?;
    let mut generations = [0; 2];
    for (id, division) in rows {
        if generations[division as usize] == 0 {
            generations[division as usize] = id;
        }
    }
    let keys = [generation_key(0), generation_key(1)];
    let refs = keys.each_ref().map(String::as_str);
    let settings = if lock {
        Settings::load_locked(db, &refs).await?
    } else {
        Settings::load(db, &refs).await?
    };
    let stored_generations = refs.map(|key| match settings.value(key) {
        Some(SettingValue::Text(marker)) => json!(marker),
        Some(SettingValue::Number(marker)) => json!(marker),
        None => json!(0),
    });
    let mut stale_picks = Vec::new();
    let query = if lock {
        "SELECT id, type_of_round, num_teams, challenger_id, challenged_id FROM tab_outroundchallenge
         WHERE type_of_round = ? ORDER BY id FOR UPDATE"
    } else {
        "SELECT id, type_of_round, num_teams, challenger_id, challenged_id FROM tab_outroundchallenge
         WHERE type_of_round = ? ORDER BY id"
    };
    for (division, (key, generation)) in refs.into_iter().zip(generations).enumerate() {
        if !generation_is_current(&settings, key, generation) {
            let mut picks = sqlx::query_as(query)
                .bind(division as i32)
                .fetch_all(&mut *db)
                .await?;
            stale_picks.append(&mut picks);
        }
    }
    Ok(ChallengeAdminState {
        generations,
        stored_generations,
        stale_picks,
    })
}

pub async fn prepare_challenge_edits(
    db: &mut MySqlConnection,
    division: i32,
    generation: i32,
    editing: Option<i32>,
) -> Result<(), sqlx::Error> {
    let key = generation_key(division);
    let stored = Settings::load_locked(db, &[&key]).await?;
    if !generation_is_current(&stored, &key, generation) {
        // Django recreates the edited row at its original ID after clearing an old generation.
        sqlx::query(
            "DELETE FROM tab_outroundchallenge WHERE type_of_round = ? AND (? IS NULL OR id <> ?)",
        )
        .bind(division)
        .bind(editing)
        .bind(editing)
        .execute(&mut *db)
        .await?;
        settings::put(db, &key, SettingValue::Number(generation)).await?;
    }
    Ok(())
}

pub async fn stage_challenge_picks(
    db: &mut MySqlConnection,
    division: i32,
    size: i32,
    active: &BTreeSet<i32>,
) -> Result<BTreeMap<i32, i32>, sqlx::Error> {
    let mut picks = challenge_picks(db, division, size, false).await?;
    picks.retain(|challenger, _| active.contains(challenger));
    Ok(picks)
}

async fn challenge_picks(
    db: &mut MySqlConnection,
    division: i32,
    size: i32,
    lock: bool,
) -> Result<BTreeMap<i32, i32>, sqlx::Error> {
    let query = if lock {
        "SELECT challenger_id, challenged_id FROM tab_outroundchallenge WHERE type_of_round = ? AND num_teams = ? FOR UPDATE"
    } else {
        "SELECT challenger_id, challenged_id FROM tab_outroundchallenge WHERE type_of_round = ? AND num_teams = ?"
    };
    Ok(sqlx::query_as(query)
        .bind(division)
        .bind(size)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

fn once_key(division: i32, generation: i32) -> String {
    format!("challenge_once_applied_{division}_{generation}")
}

async fn challenge_state(
    db: &mut MySqlConnection,
    settings: &Settings,
    division: i32,
    size: i32,
    mut entries: Vec<Entry>,
) -> Result<ChallengeState, Error> {
    let stage =
        Stage::new(division, size).ok_or(Error::Invalid("Choose a valid elimination stage."))?;
    let generation = sqlx::query_scalar::<_, Option<i32>>(
        "SELECT MIN(id) FROM tab_breakingteam WHERE type_of_team = ?",
    )
    .bind(division)
    .fetch_one(&mut *db)
    .await?
    .unwrap_or_default();
    let generation_key = generation_key(division);
    let once_key = once_key(division, generation);
    let current = Settings::load(db, &[&generation_key, &once_key]).await?;
    let mode = settings.integer("outround_pairing_mode", 0);
    let once = mode == 2;
    let enabled = matches!(mode, 1 | 2)
        && size >= 4
        && entries.len() == size as usize
        && !(once && current.flag(&once_key, false));
    let basis = if once || settings.integer("challenge_seed_basis", 1) == 1 {
        SeedBasis::Effective
    } else {
        SeedBasis::Original
    };
    if enabled {
        entries.sort_by_key(|entry| {
            (
                if basis == SeedBasis::Original {
                    entry.seed
                } else {
                    entry.effective
                },
                entry.team,
            )
        });
    }
    let picks = if enabled && generation_is_current(&current, &generation_key, generation) {
        let active = entries.iter().map(|entry| entry.team).collect();
        stage_challenge_picks(db, division, size, &active).await?
    } else {
        BTreeMap::new()
    };
    Ok(ChallengeState {
        stage,
        enabled,
        entries,
        picks,
        generation,
        basis,
        once,
    })
}

pub async fn prepare(
    db: &mut MySqlConnection,
    settings: &Settings,
    prior: Stage,
) -> Result<ChallengeState, Error> {
    if prior.size < 4 {
        return Err(Error::Invalid("There are no more rounds to pair."));
    }
    let existing = board_snapshot::capture(db, Pairings::Outround).await?;
    let previous: BTreeMap<_, _> = existing
        .into_iter()
        .filter(|(_, snapshot)| {
            snapshot.division == Some(prior.division)
                && snapshot.num_teams.is_some_and(|size| size >= prior.size)
        })
        .collect();
    let pending = previous.values().any(|snapshot| snapshot.victor == Some(0));
    if pending {
        return Err(Error::Invalid(
            "Enter the previous elimination outcomes before pairing.",
        ));
    }
    if !previous.is_empty() && !previous.values().any(|snapshot| prior.matches(snapshot)) {
        return Err(Error::Invalid("The previous stage has no pairings."));
    }
    let entries = eligible(db, prior.division, &previous).await?;
    if stage_size(entries.len() as i32) != Some(prior.size / 2) {
        return Err(Error::Invalid(
            "The remaining teams do not match this stage of the bracket.",
        ));
    }
    challenge_state(db, settings, prior.division, prior.size / 2, entries).await
}

pub async fn set_pick(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    prior: Stage,
    challenger: i32,
    opponent: Option<i32>,
) -> Result<(), Error> {
    if opponent == Some(challenger) {
        return Err(Error::Invalid("A team cannot challenge itself."));
    }
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    staff_actor(&mut db, app, actor, headers).await?;
    let settings = Settings::load(&mut db, SETTINGS).await?;
    let state = match prepare(&mut db, &settings, prior).await {
        Ok(state) if state.enabled => state,
        Ok(_) | Err(Error::Invalid(_)) => {
            return Err(Error::Invalid(
                "Challenge entries are not available for this round.",
            ));
        }
        Err(error) => return Err(error),
    };
    let active: BTreeSet<_> = state.entries.iter().map(|entry| entry.team).collect();
    if !active.contains(&challenger) || opponent.is_some_and(|id| !active.contains(&id)) {
        return Err(Error::Invalid(if opponent.is_some() {
            "Selected teams are not in this challenge pool."
        } else {
            "Selected team is not in this challenge pool."
        }));
    }
    prepare_challenge_edits(&mut db, prior.division, state.generation, None).await?;
    if let Some(opponent) = opponent {
        let size = state.stage.size;
        let mut picks = challenge_picks(&mut db, prior.division, size, true).await?;
        if picks.iter().any(|(&owner, &target)| {
            owner != challenger && (owner == opponent || target == challenger || target == opponent)
        }) {
            return Err(Error::Invalid(
                "One of these teams already has a challenge pick.",
            ));
        }
        let updating = picks.contains_key(&challenger);
        picks.retain(|owner, _| active.contains(owner));
        picks.insert(challenger, opponent);
        let seeds = seeds(&state.entries);
        outrounds::challenge(&seeds, state.basis, &picks).map_err(challenge_error)?;
        if updating {
            sqlx::query("UPDATE tab_outroundchallenge SET challenged_id = ? WHERE num_teams = ? AND type_of_round = ? AND challenger_id = ?")
                .bind(opponent).bind(size).bind(prior.division).bind(challenger).execute(&mut *db).await?;
        } else {
            sqlx::query("INSERT INTO tab_outroundchallenge (num_teams, type_of_round, challenger_id, challenged_id) VALUES (?, ?, ?, ?)")
                .bind(size).bind(prior.division).bind(challenger).bind(opponent).execute(&mut *db).await?;
        }
    } else {
        sqlx::query("DELETE FROM tab_outroundchallenge WHERE type_of_round = ? AND num_teams = ? AND challenger_id = ?")
            .bind(prior.division).bind(state.stage.size).bind(challenger).execute(&mut *db).await?;
    }
    db.commit().await?;
    Ok(())
}

fn seeds(entries: &[Entry]) -> Vec<Seed> {
    entries
        .iter()
        .map(|entry| Seed {
            team: entry.team,
            original: entry.seed,
            effective: entry.effective,
        })
        .collect()
}

fn challenge_error(error: outrounds::ChallengeError) -> Error {
    match error {
        outrounds::ChallengeError::UnavailableTeam => {
            Error::Invalid("A challenge refers to a team outside this stage.")
        }
        outrounds::ChallengeError::RepeatedTeam => {
            Error::Invalid("Each team may appear in at most one challenge.")
        }
        outrounds::ChallengeError::MissingOpponent => {
            Error::Invalid("The challenge picks do not leave valid opponents.")
        }
        _ => Error::Invalid("The bracket or effective seeds are inconsistent."),
    }
}

pub async fn pair_next(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    prior: Stage,
) -> Result<Stage, Error> {
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    let user = staff_actor(&mut db, app, actor, headers).await?;
    let settings = Settings::load(&mut db, SETTINGS).await?;
    let state = prepare(&mut db, &settings, prior).await?;
    let target = state.stage;
    let before = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    let remove: Vec<_> = before
        .iter()
        .filter(|(_, snapshot)| {
            snapshot.division == Some(prior.division)
                && snapshot.num_teams.is_some_and(|size| size < prior.size)
        })
        .map(|(&id, _)| id)
        .collect();
    let name = format!("Round-of-{}-{}", prior.size, prior.division_name());
    let backup = app
        .backups
        .start_named(&mut db, format!("Before Pairing Round {name}"), 4, name)
        .await
        .map_err(Error::Invalid)?;
    publication::refresh_division(&mut db, &settings, prior.division).await?;
    entity_store::delete_outrounds(&mut db, &remove).await?;
    create_stage(&mut db, user, &settings, state).await?;
    let after = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    board_snapshot::audit_pairings(&mut db, &before, &after, user, "staff elimination pairing")
        .await?;
    let published = backup.finish().await.map_err(Error::Invalid)?;
    db.commit().await?;
    published.keep();
    app.public_cache.evict_outround_publication(prior.division);
    Ok(target)
}

async fn create_stage(
    db: &mut MySqlConnection,
    user: i32,
    settings: &Settings,
    state: ChallengeState,
) -> Result<(), Error> {
    let stage = state.stage;
    let seeds = seeds(&state.entries);
    let pairs = if state.enabled {
        let draw =
            outrounds::challenge(&seeds, state.basis, &state.picks).map_err(challenge_error)?;
        crate::staff::elimination_seeds::save(
            db,
            stage.division,
            stage.size,
            state.generation,
            Some(&draw.seeds),
        )
        .await?;
        for entry in &state.entries {
            let effective = draw.seeds[&entry.team];
            update_seed(db, user, entry, effective).await?;
        }
        if state.once {
            settings::put(
                db,
                &once_key(stage.division, state.generation),
                SettingValue::Number(1),
            )
            .await?;
        }
        draw.pairings
    } else {
        crate::staff::elimination_seeds::save(
            db,
            stage.division,
            stage.size,
            state.generation,
            None,
        )
        .await?;
        outrounds::standard(&seeds, stage.size as usize).map_err(challenge_error)?
    };
    if pairs.is_empty() {
        return Err(Error::Invalid(
            "No matchups can be formed from these seeds.",
        ));
    }
    let rooms: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM tab_roomcheckin WHERE round_number = 0")
            .fetch_one(&mut *db)
            .await?;
    if rooms < pairs.len() as i64 {
        return Err(Error::Invalid(
            "Check in enough rooms for this elimination stage.",
        ));
    }
    let assigned =
        board_outrounds::sides_many(db, &pairs, settings.flag("sidelock", false)).await?;
    if !assigned.is_empty() {
        let mut insert = QueryBuilder::<MySql>::new(
            "INSERT INTO tab_outround (num_teams, type_of_round, gov_team_id, opp_team_id, victor, sidelock, choice) ",
        );
        insert.push_values(
            &assigned,
            |mut values, &(government, opposition, locked)| {
                values
                    .push_bind(stage.size)
                    .push_bind(stage.division)
                    .push_bind(government)
                    .push_bind(opposition)
                    .push_bind(0_i32)
                    .push_bind(locked)
                    .push_bind(0_i32);
            },
        );
        insert.build().execute(&mut *db).await?;
    }
    settings::put(
        db,
        PAIRING_PUBLIC[stage.division as usize],
        SettingValue::Number(0),
    )
    .await?;
    Ok(())
}

async fn update_seed(
    db: &mut MySqlConnection,
    user: i32,
    entry: &Entry,
    effective: i32,
) -> Result<(), Error> {
    if entry.effective != effective {
        sqlx::query("UPDATE tab_breakingteam SET effective_seed = ? WHERE id = ?")
            .bind(effective)
            .bind(entry.id)
            .execute(&mut *db)
            .await?;
        board_snapshot::record(
            db,
            "breakingteam",
            entry.id,
            user,
            entry.name.clone(),
            json!({"effective_seed": {"before": entry.effective, "after": effective}}),
            false,
        )
        .await?;
    }
    Ok(())
}

pub async fn release(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    stage: Stage,
    action: Option<bool>,
) -> Result<i32, Error> {
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    staff_actor(&mut db, app, actor, headers).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tab_outround WHERE type_of_round = ? AND num_teams = ?)",
    )
    .bind(stage.division)
    .bind(stage.size)
    .fetch_one(&mut *db)
    .await?;
    if !exists {
        return Err(Error::Missing);
    }
    let key = VISIBILITY[stage.division as usize];
    let before = Settings::load(&mut db, &VISIBILITY).await?;
    let limit = before.integer(key, 256);
    let visible = limit <= stage.size;
    let release = action.unwrap_or(!visible);
    if release == visible {
        return Ok(limit);
    }
    publication::refresh_division(&mut db, &before, stage.division).await?;
    let limit = if release { stage.size } else { stage.size * 2 };
    settings::put(&mut db, key, SettingValue::Number(limit)).await?;
    let after = Settings::load(&mut db, &VISIBILITY).await?;
    publication::refresh_division(&mut db, &after, stage.division).await?;
    db.commit().await?;
    app.public_cache.evict_outround_publication(stage.division);
    Ok(limit)
}

pub async fn ballot(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    id: i32,
    winner: i32,
    revision: &str,
) -> Result<Stage, Error> {
    if !matches!(winner, 1..=4) {
        return Err(Error::Invalid("Select a winner."));
    }
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    let user = staff_actor(&mut db, app, actor, headers).await?;
    let before = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    let original = before.get(&id).cloned().ok_or(Error::Missing)?;
    if !revision.is_empty() && revision != original.revision() {
        return Err(Error::Invalid(
            "This pairing changed. Reload it before saving.",
        ));
    }
    let stage = Stage::new(
        original.division.ok_or(Error::Missing)?,
        original.num_teams.ok_or(Error::Missing)?,
    )
    .ok_or(Error::Missing)?;
    let mut current = original.clone();
    current.victor = Some(winner);
    let (won, lost) = winner_loser(&current).ok_or(Error::Missing)?;
    sqlx::query("UPDATE tab_outround SET victor = ? WHERE id = ?")
        .bind(winner)
        .bind(id)
        .execute(&mut *db)
        .await?;
    if let Some((old_winner, _)) = winner_loser(&original)
        && old_winner != won
    {
        let other: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tab_outround WHERE type_of_round = ? AND num_teams < ? AND ? IN (gov_team_id, opp_team_id))",
        ).bind(stage.division).bind(stage.size).bind(old_winner).fetch_one(&mut *db).await?;
        if other {
            return Err(Error::Invalid(
                "Re-pair the later stage before changing its qualifying team.",
            ));
        }
    }
    let seeded = sqlx::query_as::<_, (i32, i32, String, i32, i32)>(
        "SELECT b.id, b.team_id, t.name, b.seed, b.effective_seed
         FROM tab_breakingteam b JOIN tab_team t ON t.id = b.team_id
         WHERE b.type_of_team = ? AND b.team_id IN (?, ?)",
    )
    .bind(stage.division)
    .bind(won)
    .bind(lost)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|(id, team, name, seed, effective)| Entry {
        id,
        team,
        name,
        seed,
        effective,
    })
    .collect::<Vec<_>>();
    let [first, second] = seeded.as_slice() else {
        return Err(Error::Invalid("Both teams must have a break seed."));
    };
    if first.team == second.team {
        return Err(Error::Invalid("Both teams must have a break seed."));
    }
    let (winning, losing) = if first.team == won {
        (first, second)
    } else {
        (second, first)
    };
    board_snapshot::audit_pairings(
        &mut db,
        &BTreeMap::from([(id, original)]),
        &BTreeMap::from([(id, current)]),
        user,
        "staff outround result",
    )
    .await?;
    // A staff ballot transfers a seed only when the lower-seeded team wins.
    if losing.effective < winning.effective {
        update_seed(&mut db, user, winning, losing.effective).await?;
        update_seed(&mut db, user, losing, losing.seed).await?;
    }
    db.commit().await?;
    Ok(stage)
}

pub async fn choice(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    id: i32,
    revision: &str,
) -> Result<(Stage, i32, String), Error> {
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    let user = staff_actor(&mut db, app, actor, headers).await?;
    let before = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    let original = before.get(&id).ok_or(Error::Missing)?;
    if !revision.is_empty() && original.revision() != revision {
        return Err(Error::Invalid(
            "This pairing changed. Reload it before saving.",
        ));
    }
    let stage = Stage::new(
        original.division.ok_or(Error::Missing)?,
        original.num_teams.ok_or(Error::Missing)?,
    )
    .ok_or(Error::Missing)?;
    let value = (original.choice.unwrap_or_default() + 1).rem_euclid(3);
    sqlx::query("UPDATE tab_outround SET choice = ? WHERE id = ?")
        .bind(value)
        .bind(id)
        .execute(&mut *db)
        .await?;
    let mut after = original.clone();
    after.choice = Some(value);
    let current_revision = after.revision();
    board_snapshot::audit_pairings(
        &mut db,
        &BTreeMap::from([(id, original.clone())]),
        &BTreeMap::from([(id, after)]),
        user,
        "staff choice correction",
    )
    .await?;
    db.commit().await?;
    Ok((stage, value, current_revision))
}
