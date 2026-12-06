use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes, HttpBody, to_bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use sqlx::{AssertSqlSafe, MySql, MySqlConnection, Row, pool::PoolConnection};
use tokio::sync::watch;

use crate::{App, auth::legacy_session::Actor, unavailable};

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum Page {
    Home,
    AccessError,
    Teams,
    Judges,
    Pairings(Option<i32>),
    MissingBallots,
    TeamRankings,
    SpeakerRankings,
    Ballots,
    Outrounds(i32),
    Motions,
    TabCards,
    LiveResults,
    StaffTeamRankings,
    StaffSpeakerRankings,
}

type Dependency = (&'static str, &'static str);

const SETTINGS: Dependency = ("tab_tabsettings", "id, `key`, value, value_string");
const DISPLAY: Dependency = (
    "tab_publicdisplaysetting",
    "id, slug, display_type, is_enabled, include_speaks, include_ranks, max_visible, round_number",
);
const TEAMS: Dependency = (
    "tab_team",
    "id, name, seed, checked_in, school_id, hybrid_school_id, tiebreaker, ranking_public",
);
const MEMBERS: Dependency = ("tab_team_debaters", "id, team_id, debater_id");
const DEBATERS: Dependency = ("tab_debater", "id, name, novice_status, tiebreaker");
const ROUNDS: Dependency = (
    "tab_round",
    "id, round_number, victor, pullup, gov_team_id, opp_team_id, room_id, chair_id",
);
const OUTROUNDS: Dependency = (
    "tab_outround",
    "id, num_teams, type_of_round, victor, chair_id, gov_team_id, opp_team_id, room_id, sidelock, choice",
);
// Django keeps a rendered bracket warm after a ballot save. Visibility settings
// and changes to the published pairings still invalidate the cache immediately.
const OUTROUND_PAIRINGS: Dependency = (
    "tab_outround",
    "id, num_teams, type_of_round, chair_id, gov_team_id, opp_team_id, room_id, sidelock, choice",
);
pub(crate) const BRACKET_REVISION: &str = "COALESCE((SELECT a.id FROM tab_auditevent a
    JOIN django_content_type t ON t.id = a.content_type_id
    WHERE t.app_label = 'tab' AND t.model = 'outround'
      AND a.changes->>'$.public.source' IN ('board correction', 'staff elimination pairing', 'board pairing')
    ORDER BY a.id DESC LIMIT 1), 0)";
const BYES: Dependency = ("tab_bye", "id, bye_team_id, round_number");
const NO_SHOWS: Dependency = ("tab_noshow", "id, no_show_team_id, round_number");
const SCORES: Dependency = (
    "tab_roundstats",
    "id, debater_id, round_id, speaks, ranks, debater_role",
);
// Ballot scores are the largest input to the rankings cache. Streaming BIT_XOR
// over fixed-width 128-bit MD5 digests avoids any row-count cap or aggregation cliff.
const SCORE_VERSION: &str = "(SELECT BIT_XOR(UNHEX(MD5(
    CONCAT_WS(':', id, debater_id, round_id, speaks, ranks, COALESCE(HEX(debater_role), '~'))
))) FROM tab_roundstats)";
const SCHOOLS: Dependency = ("tab_school", "id, name");
const JUDGES: Dependency = ("tab_judge", "id, name");
const ROOMS: Dependency = ("tab_room", "id, name");
const ROSTER_LOG: Dependency = (
    "tab_publicrosterchange",
    "id, list_kind, message, involves_debaters, created_at",
);
const RANKING_GROUPS: Dependency = ("tab_rankinggroup", "id, name");
const ROUND_JUDGES: Dependency = ("tab_round_judges", "id, round_id, judge_id");

// Injective row digests using length-prefixed CONCAT_WS fields (NULL -> -1),
// avoiding JSON_ARRAY DOM and HEX() string-doubling allocations on hot tables.
fn fast_table_version(table: &str, columns: &str) -> Option<&'static str> {
    match (table, columns) {
        ("tab_tabsettings", "id, `key`, value, value_string") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(`key`), -1), COALESCE(`key`, ''), COALESCE(value, '~'), COALESCE(OCTET_LENGTH(value_string), -1), COALESCE(value_string, ''))))) FROM tab_tabsettings)",
        ),
        (
            "tab_publicdisplaysetting",
            "id, slug, display_type, is_enabled, include_speaks, include_ranks, max_visible, round_number",
        ) => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(slug), -1), COALESCE(slug, ''), COALESCE(OCTET_LENGTH(display_type), -1), COALESCE(display_type, ''), is_enabled, include_speaks, include_ranks, COALESCE(max_visible, '~'), COALESCE(round_number, '~'))))) FROM tab_publicdisplaysetting)",
        ),
        (
            "tab_team",
            "id, name, seed, checked_in, school_id, hybrid_school_id, tiebreaker, ranking_public",
        ) => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(name), -1), COALESCE(name, ''), seed, checked_in, school_id, COALESCE(hybrid_school_id, '~'), tiebreaker, ranking_public)))) FROM tab_team)",
        ),
        ("tab_team_debaters", "id, team_id, debater_id") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, team_id, debater_id)))) FROM tab_team_debaters)",
        ),
        ("tab_debater", "id, name, novice_status, tiebreaker") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(name), -1), COALESCE(name, ''), novice_status, tiebreaker)))) FROM tab_debater)",
        ),
        (
            "tab_round",
            "id, round_number, victor, pullup, gov_team_id, opp_team_id, room_id, chair_id",
        ) => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, round_number, victor, pullup, gov_team_id, opp_team_id, COALESCE(room_id, '~'), COALESCE(chair_id, '~'))))) FROM tab_round)",
        ),
        (
            "tab_outround",
            "id, num_teams, type_of_round, victor, chair_id, gov_team_id, opp_team_id, room_id, sidelock, choice",
        ) => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, num_teams, type_of_round, victor, COALESCE(chair_id, '~'), gov_team_id, opp_team_id, COALESCE(room_id, '~'), sidelock, choice)))) FROM tab_outround)",
        ),
        (
            "tab_outround",
            "id, num_teams, type_of_round, chair_id, gov_team_id, opp_team_id, room_id, sidelock, choice",
        ) => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, num_teams, type_of_round, COALESCE(chair_id, '~'), gov_team_id, opp_team_id, COALESCE(room_id, '~'), sidelock, choice)))) FROM tab_outround)",
        ),
        ("tab_bye", "id, bye_team_id, round_number") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, bye_team_id, round_number)))) FROM tab_bye)",
        ),
        ("tab_noshow", "id, no_show_team_id, round_number") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, no_show_team_id, round_number)))) FROM tab_noshow)",
        ),
        ("tab_judge", "id, name") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(name), -1), COALESCE(name, ''))))) FROM tab_judge)",
        ),
        ("tab_room", "id, name") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, COALESCE(OCTET_LENGTH(name), -1), COALESCE(name, ''))))) FROM tab_room)",
        ),
        ("tab_round_judges", "id, round_id, judge_id") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, round_id, judge_id)))) FROM tab_round_judges)",
        ),
        ("tab_outround_judges", "id, outround_id, judge_id") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, outround_id, judge_id)))) FROM tab_outround_judges)",
        ),
        ("tab_breakingteam", "id, team_id, seed, type_of_team") => Some(
            "(SELECT BIT_XOR(UNHEX(MD5(CONCAT_WS(':', id, team_id, seed, type_of_team)))) FROM tab_breakingteam)",
        ),
        _ => None,
    }
}

impl Page {
    fn dependencies(self) -> &'static [Dependency] {
        match self {
            Self::Home => &[
                SETTINGS,
                DISPLAY,
                ROUNDS,
                OUTROUNDS,
                (
                    "registration_infolink",
                    "id, title, url, description, is_active, display_order",
                ),
                (
                    "registration_infotext",
                    "id, title, text, is_active, display_order",
                ),
                ("tab_tournamentstaffrole", "id, title, names, sort_order"),
                ("mittab_public_logo", "id, updated_at"),
            ],
            Self::AccessError => &[SETTINGS, DISPLAY, ROUNDS, OUTROUNDS],
            Self::Teams => &[
                SETTINGS, DISPLAY, TEAMS, MEMBERS, DEBATERS, SCHOOLS, ROSTER_LOG,
            ],
            Self::Judges => &[
                SETTINGS,
                DISPLAY,
                JUDGES,
                SCHOOLS,
                ROSTER_LOG,
                ("tab_judge_schools", "id, judge_id, school_id"),
                ("tab_judgeexpectedcheckin", "id, judge_id, round_number"),
            ],
            Self::Pairings(_) => &[
                SETTINGS,
                DISPLAY,
                TEAMS,
                MEMBERS,
                DEBATERS,
                ROUNDS,
                OUTROUNDS,
                BYES,
                JUDGES,
                ROOMS,
                ROUND_JUDGES,
            ],
            Self::MissingBallots => &[SETTINGS, DISPLAY, TEAMS, ROUNDS, OUTROUNDS, JUDGES, ROOMS],
            Self::TeamRankings | Self::SpeakerRankings => &[
                SETTINGS, DISPLAY, TEAMS, MEMBERS, DEBATERS, ROUNDS, OUTROUNDS, BYES, NO_SHOWS,
                SCORES,
            ],
            Self::Ballots => &[
                SETTINGS, DISPLAY, TEAMS, MEMBERS, DEBATERS, ROUNDS, OUTROUNDS, SCORES,
            ],
            Self::Outrounds(_) => &[
                SETTINGS,
                DISPLAY,
                TEAMS,
                MEMBERS,
                DEBATERS,
                ROUNDS,
                OUTROUND_PAIRINGS,
                ROOMS,
                JUDGES,
                ("tab_outround_judges", "id, outround_id, judge_id"),
                ("tab_breakingteam", "id, team_id, seed, type_of_team"),
            ],
            Self::Motions => &[
                SETTINGS,
                DISPLAY,
                ROUNDS,
                OUTROUNDS,
                (
                    "tab_motion",
                    "id, round_number, outround_type, num_teams, info_slide, motion_text, is_published",
                ),
            ],
            Self::TabCards => &[
                SETTINGS,
                DISPLAY,
                TEAMS,
                MEMBERS,
                DEBATERS,
                ROUNDS,
                OUTROUNDS,
                BYES,
                NO_SHOWS,
                SCORES,
                ROOMS,
                JUDGES,
                ROUND_JUDGES,
            ],
            Self::LiveResults => &[
                SETTINGS,
                MEMBERS,
                BYES,
                NO_SHOWS,
                SCORES,
                OUTROUNDS,
                (
                    "tab_team",
                    "id, name, hybrid_school_id, school_id, break_preference",
                ),
                (
                    "tab_debater",
                    "id, name, novice_status, tiebreaker, apda_id, school_id",
                ),
                ("tab_school", "id, apda_id, name"),
                (
                    "tab_round",
                    "id, round_number, victor, gov_team_id, opp_team_id, result_entered_at",
                ),
                ("tab_breakingteam", "id, team_id, type_of_team"),
                ("tab_publishedteamplacement", "id, stage_id, team_id, place"),
                ("tab_publishedoutroundstage", "id, type_of_round, num_teams"),
            ],
            Self::StaffTeamRankings => &[
                SETTINGS,
                TEAMS,
                MEMBERS,
                DEBATERS,
                ROUNDS,
                OUTROUNDS,
                BYES,
                NO_SHOWS,
                SCORES,
                RANKING_GROUPS,
                ("tab_rankinggroup_teams", "id, rankinggroup_id, team_id"),
            ],
            Self::StaffSpeakerRankings => &[
                SETTINGS,
                TEAMS,
                MEMBERS,
                DEBATERS,
                ROUNDS,
                BYES,
                NO_SHOWS,
                SCORES,
                RANKING_GROUPS,
                (
                    "tab_rankinggroup_debaters",
                    "id, rankinggroup_id, debater_id",
                ),
            ],
        }
    }

    fn has_role_navigation(self) -> bool {
        matches!(
            self,
            Self::Home
                | Self::AccessError
                | Self::Motions
                | Self::Teams
                | Self::Judges
                | Self::TeamRankings
                | Self::SpeakerRankings
                | Self::Ballots
                | Self::TabCards
                | Self::Pairings(_)
                | Self::MissingBallots
                | Self::Outrounds(_)
        )
    }

    fn is_public_html(self) -> bool {
        !matches!(
            self,
            Self::LiveResults | Self::StaffTeamRankings | Self::StaffSpeakerRankings
        )
    }

    fn ttl(self) -> Duration {
        Duration::from_secs(match self {
            Self::AccessError => 300,
            Self::MissingBallots => 30,
            Self::StaffTeamRankings | Self::StaffSpeakerRankings => 300,
            Self::LiveResults => {
                use aws_lc_rs::rand::SecureRandom;
                let mut jitter = [0u8];
                let _ = aws_lc_rs::rand::SystemRandom::new().fill(&mut jitter);
                60 + u64::from(jitter[0] % 31)
            }
            _ => 60,
        })
    }

    fn version_sql(self) -> String {
        // Each input contributes a fixed-width digest. Including primary keys
        // keeps distinct rows distinct even when all their display values match.
        // Static table/column identifiers let us use raw_sql (text protocol),
        // skipping COM_STMT_PREPARE overhead on cold connections.
        let mut sql = String::with_capacity(2048);
        sql.push_str("SELECT CONCAT(");
        let mut first = true;
        fn push_input(sql: &mut String, first: &mut bool, part: &str) {
            if !*first {
                sql.push_str(", ");
            }
            *first = false;
            sql.push_str(part);
        }
        for &(table, columns) in self.dependencies() {
            if table == SCORES.0 {
                push_input(&mut sql, &mut first, SCORE_VERSION);
            } else if let Some(fast_expr) = fast_table_version(table, columns) {
                push_input(&mut sql, &mut first, fast_expr);
            } else {
                if !first {
                    sql.push_str(", ");
                }
                first = false;
                sql.push_str("(SELECT BIT_XOR(UNHEX(MD5(JSON_ARRAY(");
                sql.push_str(columns);
                sql.push_str(")))) FROM ");
                sql.push_str(table);
                sql.push(')');
            }
        }
        if matches!(self, Self::Outrounds(_)) {
            // Pairing a stage or correcting a bracket on Board refreshes public
            // results. The audit rows also let other processes detect it.
            push_input(&mut sql, &mut first, BRACKET_REVISION);
        }
        if matches!(self, Self::Home) {
            push_input(
                &mut sql,
                &mut first,
                "COALESCE((SELECT allow_new_registrations AND
                    (new_registrations_open_at IS NULL OR new_registrations_open_at <= UTC_TIMESTAMP(6)) AND
                    (new_registrations_close_at IS NULL OR new_registrations_close_at > UTC_TIMESTAMP(6))
                  FROM registration_registrationconfig WHERE id = 1), 1)",
            );
        }
        if matches!(self, Self::Teams | Self::Judges) {
            // The roster navigation depends on whether pairings exist and on the
            // largest outround in each division, independent of pairing details.
            push_input(&mut sql, &mut first, "EXISTS(SELECT 1 FROM tab_round)");
            push_input(
                &mut sql,
                &mut first,
                "(SELECT UNHEX(MD5(JSON_ARRAY(MAX(CASE WHEN type_of_round = 0 THEN num_teams END),
                                              MAX(CASE WHEN type_of_round = 1 THEN num_teams END))))
                          FROM tab_outround)",
            );
        }
        if matches!(self, Self::LiveResults) {
            push_input(&mut sql, &mut first, "UTC_DATE()");
            push_input(
                &mut sql,
                &mut first,
                "(SELECT IF(
                    tot >= 1 AND cnt > 0 AND done = cnt AND max_ts IS NOT NULL
                        AND TIMESTAMPDIFF(SECOND, max_ts, UTC_TIMESTAMP(6)) >= 10800,
                    1, 0)
                  FROM (
                    SELECT COALESCE(
                        (SELECT COALESCE(CAST(NULLIF(TRIM(value_string), '') AS SIGNED), value)
                         FROM tab_tabsettings WHERE `key` = 'tot_rounds' ORDER BY id LIMIT 1),
                        0
                    ) AS tot
                  ) s
                  CROSS JOIN (
                    SELECT COUNT(*) AS cnt,
                           COUNT(CASE WHEN victor <> 0 AND result_entered_at IS NOT NULL THEN 1 END) AS done,
                           MAX(result_entered_at) AS max_ts
                    FROM tab_round
                    WHERE round_number = COALESCE(
                        (SELECT COALESCE(CAST(NULLIF(TRIM(value_string), '') AS SIGNED), value)
                         FROM tab_tabsettings WHERE `key` = 'tot_rounds' ORDER BY id LIMIT 1),
                        0
                    )
                  ) r)",
            );
        }
        sql.push(')');
        sql
    }

    async fn version(self, db: &mut MySqlConnection) -> Result<Vec<u8>, sqlx::Error> {
        let sql = self.version_sql();
        let row = sqlx::raw_sql(AssertSqlSafe(sql))
            .fetch_one(&mut *db)
            .await?;
        let version: Option<Vec<u8>> = row.try_get(0)?;
        let version = version.ok_or_else(|| {
            sqlx::Error::Protocol("Public cache inputs exceeded the aggregate limit".into())
        })?;
        Ok(version)
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Audience {
    Anonymous,
    SignedIn,
    Tab,
}

impl Audience {
    fn for_actor(actor: Actor) -> Option<Self> {
        match actor {
            Actor::Anonymous => Some(Self::Anonymous),
            Actor::User { board: true, .. } => None,
            Actor::User {
                superuser: true, ..
            } => Some(Self::Tab),
            Actor::User { .. } => Some(Self::SignedIn),
        }
    }
}

struct Entry {
    version: Vec<u8>,
    verified_at: Instant,
    fresh_until: Instant,
    stale_until: Instant,
    refreshing: Arc<AtomicBool>,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Entry {
    fn response(&self) -> Response {
        let mut response = Response::new(Body::from(self.body.clone()));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers.clone();
        response
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    page: Page,
    audience: Audience,
    source: Option<String>,
}

struct Refresh(Arc<AtomicBool>);

impl Drop for Refresh {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

enum Lookup {
    Hit(Response),
    Refresh(Refresh),
    Miss,
}

enum Flight<G> {
    Leader(G),
    Wait(watch::Receiver<bool>),
}

struct RenderFlightGuard {
    cache: Arc<PublicCache>,
    key: Key,
    done: watch::Sender<bool>,
}

impl Drop for RenderFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut cache) = self.cache.0.write() {
            cache.render_in_flight.remove(&self.key);
        }
        let _ = self.done.send(true);
    }
}

struct VersionFlightGuard {
    cache: Arc<PublicCache>,
    page: Page,
    done: watch::Sender<bool>,
}

impl Drop for VersionFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut cache) = self.cache.0.write() {
            cache.version_in_flight.remove(&self.page);
        }
        let _ = self.done.send(true);
    }
}

struct BracketEntry {
    expires: Instant,
    data: Option<String>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<Key, Entry>,
    total_body_bytes: usize,
    brackets: HashMap<String, BracketEntry>,
    global_epoch: u64,
    generations: HashMap<Page, u64>,
    verified_versions: HashMap<Page, (Vec<u8>, Instant)>,
    version_in_flight: HashMap<Page, watch::Receiver<bool>>,
    render_in_flight: HashMap<Key, watch::Receiver<bool>>,
}

impl CacheState {
    fn generation(&self, page: Page) -> (u64, u64) {
        (
            self.global_epoch,
            self.generations.get(&page).copied().unwrap_or_default(),
        )
    }

    fn remove_entry(&mut self, key: &Key) {
        if let Some(removed) = self.entries.remove(key) {
            self.total_body_bytes = self.total_body_bytes.saturating_sub(removed.body.len());
        }
    }

    fn evict_page_locked(&mut self, page: Page) {
        let mut removed_bytes = 0;
        self.entries.retain(|key, entry| {
            if key.page == page {
                removed_bytes += entry.body.len();
                false
            } else {
                true
            }
        });
        self.total_body_bytes = self.total_body_bytes.saturating_sub(removed_bytes);
        self.verified_versions.remove(&page);
        *self.generations.entry(page).or_default() += 1;
    }
}

#[derive(Default)]
pub struct PublicCache(RwLock<CacheState>);

impl PublicCache {
    pub fn evict(&self, page: Page) {
        if let Ok(mut cache) = self.0.write() {
            cache.evict_page_locked(page);
        }
    }

    pub fn evict_all(&self) {
        if let Ok(mut cache) = self.0.write() {
            cache.entries.clear();
            cache.total_body_bytes = 0;
            cache.brackets.clear();
            cache.verified_versions.clear();
            cache.global_epoch = cache.global_epoch.saturating_add(1);
        }
    }

    pub fn evict_inround_pairings(&self) {
        fn is_inround_dependent(page: Page) -> bool {
            matches!(
                page,
                Page::Pairings(_)
                    | Page::MissingBallots
                    | Page::Home
                    | Page::TabCards
                    | Page::TeamRankings
                    | Page::SpeakerRankings
                    | Page::Ballots
                    | Page::LiveResults
                    | Page::StaffTeamRankings
                    | Page::StaffSpeakerRankings
            )
        }
        if let Ok(mut cache) = self.0.write() {
            let mut pages: Vec<Page> = vec![
                Page::Pairings(None),
                Page::MissingBallots,
                Page::Home,
                Page::TabCards,
                Page::TeamRankings,
                Page::SpeakerRankings,
                Page::Ballots,
                Page::LiveResults,
                Page::StaffTeamRankings,
                Page::StaffSpeakerRankings,
            ];
            for page in cache
                .entries
                .keys()
                .map(|key| key.page)
                .chain(cache.verified_versions.keys().copied())
                .chain(cache.render_in_flight.keys().map(|key| key.page))
                .chain(cache.version_in_flight.keys().copied())
                .filter(|&page| is_inround_dependent(page))
            {
                if !pages.contains(&page) {
                    pages.push(page);
                }
            }
            for page in pages {
                cache.evict_page_locked(page);
            }
        }
    }

    pub fn evict_outround_publication(&self, division: i32) {
        for page in [
            Page::Outrounds(division),
            Page::Home,
            Page::TabCards,
            Page::LiveResults,
        ] {
            self.evict(page);
        }
    }

    pub fn clear_bracket_data(&self) {
        if let Ok(mut cache) = self.0.write() {
            cache.brackets.clear();
        }
    }

    pub fn bracket_data(
        &self,
        key: String,
        render: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let now = Instant::now();
        if let Ok(cache) = self.0.read()
            && let Some(entry) = cache.brackets.get(&key).filter(|entry| entry.expires > now)
        {
            return entry.data.clone();
        }

        let data = render();
        if let Ok(mut cache) = self.0.write() {
            const MAX_BRACKETS: usize = 32;
            const MAX_BRACKET_BYTES: usize = 1024 * 1024;
            if key.len() <= MAX_BRACKET_BYTES
                && data
                    .as_ref()
                    .is_none_or(|json| json.len() <= MAX_BRACKET_BYTES)
            {
                let brackets = &mut cache.brackets;
                brackets.retain(|_, entry| entry.expires > now);
                if brackets.len() < MAX_BRACKETS {
                    use aws_lc_rs::rand::SecureRandom;
                    let mut jitter = [0u8];
                    let _ = aws_lc_rs::rand::SystemRandom::new().fill(&mut jitter);
                    brackets.entry(key).or_insert_with(|| BracketEntry {
                        expires: now + Duration::from_secs(60 + u64::from(jitter[0] % 21)),
                        data: data.clone(),
                    });
                }
            }
        }
        data
    }

    fn generation(&self, page: Page) -> Option<(u64, u64)> {
        self.0.read().ok().map(|cache| cache.generation(page))
    }

    fn has_entry(&self, key: &Key) -> bool {
        self.0
            .read()
            .is_ok_and(|cache| cache.entries.contains_key(key))
    }

    fn get_within_revalidate_window(
        &self,
        key: &Key,
        now: Instant,
        revalidate_window: Duration,
    ) -> Option<Response> {
        if revalidate_window.is_zero() {
            return None;
        }
        let cache = self.0.read().ok()?;
        let entry = cache.entries.get(key)?;
        if entry.fresh_until > now
            && now.saturating_duration_since(entry.verified_at) < revalidate_window
        {
            Some(entry.response())
        } else {
            None
        }
    }

    fn recent_verified_version(
        &self,
        page: Page,
        now: Instant,
        revalidate_window: Duration,
    ) -> Option<(Vec<u8>, Instant)> {
        if revalidate_window.is_zero() {
            return None;
        }
        let cache = self.0.read().ok()?;
        let (version, verified_at) = cache.verified_versions.get(&page)?;
        (now.saturating_duration_since(*verified_at) < revalidate_window)
            .then(|| (version.clone(), *verified_at))
    }

    fn record_verified_version(
        &self,
        page: Page,
        generation: (u64, u64),
        version: Vec<u8>,
        verified_at: Instant,
    ) {
        if let Ok(mut cache) = self.0.write()
            && cache.generation(page) == generation
        {
            cache.verified_versions.insert(page, (version, verified_at));
        }
    }

    fn begin_version_flight(self: &Arc<Self>, page: Page) -> Flight<VersionFlightGuard> {
        let Ok(mut cache) = self.0.write() else {
            let (done, _) = watch::channel(false);
            return Flight::Leader(VersionFlightGuard {
                cache: self.clone(),
                page,
                done,
            });
        };
        if let Some(rx) = cache.version_in_flight.get(&page) {
            return Flight::Wait(rx.clone());
        }
        let (done, rx) = watch::channel(false);
        cache.version_in_flight.insert(page, rx);
        Flight::Leader(VersionFlightGuard {
            cache: self.clone(),
            page,
            done,
        })
    }

    fn begin_render_flight(self: &Arc<Self>, key: &Key) -> Flight<RenderFlightGuard> {
        let Ok(mut cache) = self.0.write() else {
            let (done, _) = watch::channel(false);
            return Flight::Leader(RenderFlightGuard {
                cache: self.clone(),
                key: key.clone(),
                done,
            });
        };
        if let Some(rx) = cache.render_in_flight.get(key) {
            return Flight::Wait(rx.clone());
        }
        let (done, rx) = watch::channel(false);
        cache.render_in_flight.insert(key.clone(), rx);
        Flight::Leader(RenderFlightGuard {
            cache: self.clone(),
            key: key.clone(),
            done,
        })
    }

    fn get(&self, key: &Key, version: &[u8], verified_at: Instant) -> Lookup {
        let Ok(mut cache) = self.0.write() else {
            return Lookup::Miss;
        };
        let Some(entry) = cache.entries.get_mut(key) else {
            return Lookup::Miss;
        };
        let now = Instant::now();
        if entry.version != version || entry.stale_until <= now {
            return Lookup::Miss;
        }
        entry.verified_at = verified_at;
        if entry.fresh_until <= now && !entry.refreshing.swap(true, Ordering::Relaxed) {
            return Lookup::Refresh(Refresh(entry.refreshing.clone()));
        }
        Lookup::Hit(entry.response())
    }

    fn insert(&self, key: Key, generation: (u64, u64), entry: Entry) {
        const MAX_ENTRIES: usize = 128;
        const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
        let Ok(mut cache) = self.0.write() else {
            return;
        };
        if cache.generation(key.page) != generation {
            return;
        }
        cache.remove_entry(&key);
        let incoming_bytes = entry.body.len();
        while (cache.entries.len() >= MAX_ENTRIES
            || cache.total_body_bytes.saturating_add(incoming_bytes) > MAX_CACHE_BYTES)
            && let Some(expiring) = cache
                .entries
                .iter()
                .min_by_key(|(_, value)| value.stale_until)
                .map(|(key, _)| key.clone())
        {
            cache.remove_entry(&expiring);
        }
        cache
            .verified_versions
            .insert(key.page, (entry.version.clone(), entry.verified_at));
        cache.total_body_bytes = cache.total_body_bytes.saturating_add(incoming_bytes);
        cache.entries.insert(key, entry);
    }
}

pub async fn render_batched(
    app: &App,
    actor: Actor,
    page: Page,
    load: impl for<'db> AsyncFnOnce(
        &'db mut MySqlConnection,
        Option<&str>,
    ) -> Result<(Option<Vec<u8>>, Response), sqlx::Error>,
) -> Response {
    render_batched_response(app, actor, page, load)
        .await
        .unwrap_or_else(|error| {
            crate::http::support::log_internal_error("public_cache::render_batched", &error);
            unavailable()
        })
}

/// Ensures a pooled connection used for a raw `START TRANSACTION READ ONLY ... COMMIT`
/// batch is closed rather than returned to the pool if the batch fails or is cancelled
/// before `COMMIT` completes.
struct ReadOnlyConnGuard(Option<PoolConnection<MySql>>);

impl ReadOnlyConnGuard {
    fn conn(&mut self) -> &mut MySqlConnection {
        self.0.as_mut().expect("connection present")
    }

    fn disarm(mut self) {
        let _ = self.0.take();
    }
}

impl Drop for ReadOnlyConnGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.0.take() {
            tokio::spawn(async move {
                let _ = conn.close().await;
            });
        }
    }
}

async fn render_batched_response(
    app: &App,
    actor: Actor,
    page: Page,
    load: impl for<'db> AsyncFnOnce(
        &'db mut MySqlConnection,
        Option<&str>,
    ) -> Result<(Option<Vec<u8>>, Response), sqlx::Error>,
) -> Result<Response, sqlx::Error> {
    let cache_key = app
        .cache_public_pages
        .then(|| Audience::for_actor(actor))
        .flatten()
        .filter(|audience| !page.has_role_navigation() || *audience != Audience::SignedIn)
        .map(|audience| Key {
            page,
            audience,
            source: None,
        });

    let mut refresh = None;
    let mut render_guard = None;
    if let Some(key) = &cache_key {
        let mut waited_for_leader = false;
        loop {
            if let Some(response) = app.public_cache.get_within_revalidate_window(
                key,
                Instant::now(),
                app.cache_revalidate_window,
            ) {
                return Ok(response);
            }
            if app.public_cache.has_entry(key)
                && let Some((version, verified_at)) = load_coalesced_version(app, page).await
            {
                match app.public_cache.get(key, &version, verified_at) {
                    Lookup::Hit(response) => return Ok(response),
                    Lookup::Refresh(guard) => {
                        refresh = Some(guard);
                        break;
                    }
                    Lookup::Miss => {}
                }
            }
            match app.public_cache.begin_render_flight(key) {
                Flight::Leader(guard) => {
                    render_guard = Some(guard);
                    break;
                }
                Flight::Wait(rx) => {
                    wait_for_flight(rx).await;
                    if waited_for_leader {
                        break;
                    }
                    waited_for_leader = true;
                }
            }
        }
    }

    let _render_guard = render_guard;
    let _refresh = refresh;
    let generation = cache_key
        .as_ref()
        .and_then(|key| app.public_cache.generation(key.page));
    let version_sql = cache_key.as_ref().map(|_| page.version_sql());
    let mut guard = ReadOnlyConnGuard(Some(app.db.acquire().await?));
    let (version, response) = load(guard.conn(), version_sql.as_deref()).await?;
    guard.disarm();
    let (Some(key), Some(version), Some(generation)) = (cache_key, version, generation) else {
        return Ok(response);
    };
    store_response(app, page, key, version, generation, response).await
}

pub async fn render(
    app: &App,
    actor: Actor,
    page: Page,
    load: impl for<'db> AsyncFnOnce(&'db mut MySqlConnection) -> Result<Response, sqlx::Error>,
) -> Response {
    render_response(app, actor, page, None, load)
        .await
        .unwrap_or_else(|error| {
            crate::http::support::log_internal_error("public_cache::render", &error);
            unavailable()
        })
}

pub async fn home(
    app: &App,
    actor: Actor,
    legacy_logo_href: Option<String>,
    load: impl for<'db> AsyncFnOnce(&'db mut MySqlConnection) -> Result<Response, sqlx::Error>,
) -> Response {
    render_response(app, actor, Page::Home, legacy_logo_href, load)
        .await
        .unwrap_or_else(|error| {
            crate::http::support::log_internal_error("public_cache::home", &error);
            unavailable()
        })
}

pub async fn live_results(
    app: &App,
    load: impl for<'db> AsyncFnOnce(&'db mut MySqlConnection) -> Result<Response, sqlx::Error>,
) -> Response {
    render_response(app, Actor::Anonymous, Page::LiveResults, None, load)
        .await
        .unwrap_or_else(|error| {
            crate::http::support::log_internal_error("public_cache::live_results", &error);
            unavailable()
        })
}

async fn wait_for_flight(mut rx: watch::Receiver<bool>) {
    let _ = tokio::time::timeout(Duration::from_secs(15), rx.wait_for(|&done| done)).await;
}

async fn load_coalesced_version(app: &App, page: Page) -> Option<(Vec<u8>, Instant)> {
    let now = Instant::now();
    if let Some(found) =
        app.public_cache
            .recent_verified_version(page, now, app.cache_revalidate_window)
    {
        return Some(found);
    }
    match app.public_cache.begin_version_flight(page) {
        Flight::Wait(rx) => {
            wait_for_flight(rx).await;
            app.public_cache.recent_verified_version(
                page,
                Instant::now(),
                app.cache_revalidate_window.max(Duration::from_millis(50)),
            )
        }
        Flight::Leader(_guard) => {
            let generation = app.public_cache.generation(page)?;
            let mut db = app.db.acquire().await.ok()?;
            match page.version(&mut db).await {
                Ok(version) => {
                    let verified_at = Instant::now();
                    app.public_cache.record_verified_version(
                        page,
                        generation,
                        version.clone(),
                        verified_at,
                    );
                    Some((version, verified_at))
                }
                Err(error) => {
                    eprintln!("Public cache version check failed: {error}");
                    None
                }
            }
        }
    }
}

async fn render_response(
    app: &App,
    actor: Actor,
    page: Page,
    source: Option<String>,
    load: impl for<'db> AsyncFnOnce(&'db mut MySqlConnection) -> Result<Response, sqlx::Error>,
) -> Result<Response, sqlx::Error> {
    // Board always renders through its own authorization and projection.
    let cache_key = app
        .cache_public_pages
        .then(|| Audience::for_actor(actor))
        .flatten()
        .filter(|audience| !page.has_role_navigation() || *audience != Audience::SignedIn)
        .map(|audience| Key {
            page,
            audience,
            source,
        });

    let mut refresh = None;
    let mut render_guard = None;
    if let Some(key) = &cache_key {
        let mut waited_for_leader = false;
        loop {
            // Fast path: warm entry within the bounded revalidation window requires zero DB reads.
            if let Some(response) = app.public_cache.get_within_revalidate_window(
                key,
                Instant::now(),
                app.cache_revalidate_window,
            ) {
                return Ok(response);
            }
            // Coalesced validation: if an entry exists, check its version with at most one DB query
            // per page across concurrent callers.
            if app.public_cache.has_entry(key)
                && let Some((version, verified_at)) = load_coalesced_version(app, page).await
            {
                match app.public_cache.get(key, &version, verified_at) {
                    Lookup::Hit(response) => return Ok(response),
                    Lookup::Refresh(guard) => {
                        refresh = Some(guard);
                        break;
                    }
                    Lookup::Miss => {}
                }
            }
            // Single-flight for cold misses and version-changed entries: followers wait before
            // acquiring a DB connection so bursts cannot stampede the connection pool.
            match app.public_cache.begin_render_flight(key) {
                Flight::Leader(guard) => {
                    render_guard = Some(guard);
                    break;
                }
                Flight::Wait(rx) => {
                    wait_for_flight(rx).await;
                    if waited_for_leader {
                        break;
                    }
                    waited_for_leader = true;
                }
            }
        }
    }

    let _render_guard = render_guard;
    // Force Refresh must also invalidate an in-flight render using old data.
    let generation = cache_key
        .as_ref()
        .and_then(|key| app.public_cache.generation(key.page));
    let mut db = app.db.begin().await?;
    if page == Page::LiveResults {
        crate::staff::pairing::lock_round_if_configured(&mut db).await?;
    }
    let version = if cache_key.is_some() {
        match page.version(&mut db).await {
            Ok(version) => Some(version),
            Err(error) => {
                eprintln!("Public cache version query failed during render: {error}");
                None
            }
        }
    } else {
        None
    };
    if refresh.is_none()
        && let (Some(key), Some(version)) = (&cache_key, &version)
    {
        match app.public_cache.get(key, version, Instant::now()) {
            Lookup::Hit(response) => {
                db.commit().await?;
                return Ok(response);
            }
            Lookup::Refresh(guard) => refresh = Some(guard),
            Lookup::Miss => {}
        }
    }

    let _refresh = refresh;
    let response = load(&mut db).await?;
    db.commit().await?;
    let (Some(key), Some(version), Some(generation)) = (cache_key, version, generation) else {
        return Ok(response);
    };
    store_response(app, page, key, version, generation, response).await
}

async fn store_response(
    app: &App,
    page: Page,
    key: Key,
    version: Vec<u8>,
    generation: (u64, u64),
    response: Response,
) -> Result<Response, sqlx::Error> {
    let public_redirect = page != Page::TabCards
        && response.status() == StatusCode::FOUND
        && response
            .headers()
            .get(header::LOCATION)
            .is_some_and(|location| location == "/public/access-error/");
    if !(response.status() == StatusCode::OK || public_redirect)
        || response.headers().contains_key(header::SET_COOKIE)
    {
        return Ok(response);
    }
    let (mut parts, body) = response.into_parts();
    const MAX_BODY: usize = 4 * 1024 * 1024;
    // These handlers return fixed bodies. Streamed or oversized responses stay live.
    if body
        .size_hint()
        .upper()
        .is_none_or(|size| size > MAX_BODY as u64)
    {
        eprintln!("Public cache skipped oversized or streamed response.");
        return Ok(Response::from_parts(parts, body));
    }
    let body = to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| sqlx::Error::Protocol("Could not buffer the public page".into()))?;
    parts
        .headers
        .append(header::VARY, HeaderValue::from_static("Cookie"));
    // Shared caching requires the proxy to bypass requests with session cookies.
    // Signed-in audiences and redirects always keep private response headers.
    if app.cache_shared_public_pages
        && parts.status == StatusCode::OK
        && key.audience == Audience::Anonymous
        && page.is_public_html()
    {
        parts.headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=10, s-maxage=10, must-revalidate"),
        );
    }
    let now = Instant::now();
    let fresh_until = now + page.ttl();
    let stale_until = fresh_until
        + if page.is_public_html() {
            page.ttl().max(Duration::from_secs(30))
        } else {
            Duration::ZERO
        };
    app.public_cache.insert(
        key,
        generation,
        Entry {
            version,
            verified_at: now,
            fresh_until,
            stale_until,
            refreshing: Arc::default(),
            status: parts.status,
            headers: parts.headers.clone(),
            body: body.clone(),
        },
    );
    Ok(Response::from_parts(parts, Body::from(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_staff_rankings_evicts_only_the_requested_fragment() {
        let cache = PublicCache::default();
        let key = |page, audience| Key {
            page,
            audience,
            source: None,
        };
        let target = Page::StaffTeamRankings;
        let kept = Page::StaffSpeakerRankings;
        let now = Instant::now();
        let entry = || Entry {
            version: vec![1],
            verified_at: now,
            fresh_until: now + Duration::from_secs(60),
            stale_until: now + Duration::from_secs(60),
            refreshing: Arc::default(),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: Bytes::from_static(b"rankings"),
        };
        for page in [target, kept, Page::TeamRankings] {
            for audience in [Audience::Tab, Audience::SignedIn] {
                cache.insert(key(page, audience), (0, 0), entry());
            }
        }
        let in_flight_generation = cache.generation(target).unwrap();
        cache.evict(target);
        cache.insert(key(target, Audience::Tab), in_flight_generation, entry());
        for audience in [Audience::Tab, Audience::SignedIn] {
            assert!(!cache.has_entry(&key(target, audience)));
            assert!(cache.has_entry(&key(kept, audience)));
            assert!(cache.has_entry(&key(Page::TeamRankings, audience)));
        }
        let new_generation = cache.generation(target).unwrap();
        cache.insert(key(target, Audience::Tab), new_generation, entry());
        assert!(cache.has_entry(&key(target, Audience::Tab)));
    }

    #[test]
    fn stale_entries_require_the_same_version_and_allow_only_one_refresh() {
        let cache = PublicCache::default();
        let key = Key {
            page: Page::TeamRankings,
            audience: Audience::Anonymous,
            source: None,
        };
        let now = Instant::now();
        cache.insert(
            key.clone(),
            (0, 0),
            Entry {
                version: vec![1],
                verified_at: now,
                fresh_until: now,
                stale_until: now + Duration::from_secs(60),
                refreshing: Arc::default(),
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: Bytes::from_static(b"published"),
            },
        );
        assert!(matches!(cache.get(&key, &[2], now), Lookup::Miss));
        let Lookup::Refresh(refresh) = cache.get(&key, &[1], now) else {
            panic!("the first expired request should refresh the entry");
        };
        assert!(matches!(cache.get(&key, &[1], now), Lookup::Hit(_)));
        assert!(matches!(
            cache.get(
                &Key {
                    audience: Audience::Tab,
                    ..key.clone()
                },
                &[1],
                now,
            ),
            Lookup::Miss,
        ));
        drop(refresh);
        assert!(matches!(cache.get(&key, &[1], now), Lookup::Refresh(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_flight_retains_completion_even_when_leader_finishes_before_follower_awaits() {
        let cache = Arc::new(PublicCache::default());
        let key = Key {
            page: Page::Pairings(None),
            audience: Audience::Anonymous,
            source: None,
        };
        let Flight::Leader(guard) = cache.begin_render_flight(&key) else {
            panic!("first caller should become render leader");
        };
        let Flight::Wait(rx) = cache.begin_render_flight(&key) else {
            panic!("concurrent caller should wait behind active leader");
        };
        // Leader finishes and drops guard BEFORE follower starts awaiting.
        drop(guard);
        tokio::time::timeout(Duration::from_secs(1), wait_for_flight(rx))
            .await
            .expect("completed flight should wake follower immediately");
        assert!(matches!(cache.begin_render_flight(&key), Flight::Leader(_)));
    }

    #[test]
    fn evict_all_and_inround_evict_invalidate_cold_in_flight_renders() {
        let cache = Arc::new(PublicCache::default());
        let now = Instant::now();
        let make_entry = || Entry {
            version: vec![1],
            verified_at: now,
            fresh_until: now + Duration::from_secs(60),
            stale_until: now + Duration::from_secs(60),
            refreshing: Arc::default(),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: Bytes::from_static(b"stale"),
        };

        let teams_key = Key {
            page: Page::Teams,
            audience: Audience::Anonymous,
            source: None,
        };
        let gen_before_restore = cache.generation(Page::Teams).unwrap();
        cache.evict_all();
        cache.insert(teams_key.clone(), gen_before_restore, make_entry());
        assert!(!cache.has_entry(&teams_key));

        let hist_key = Key {
            page: Page::Pairings(Some(2)),
            audience: Audience::Anonymous,
            source: None,
        };
        let Flight::Leader(_flight) = cache.begin_render_flight(&hist_key) else {
            panic!("expected leader");
        };
        let gen_before_pair = cache.generation(Page::Pairings(Some(2))).unwrap();
        cache.evict_inround_pairings();
        cache.insert(hist_key.clone(), gen_before_pair, make_entry());
        assert!(!cache.has_entry(&hist_key));
    }
}
