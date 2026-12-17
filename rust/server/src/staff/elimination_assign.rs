use std::collections::{BTreeMap, BTreeSet, HashMap};

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use axum::http::HeaderMap;
use mittab_tabulation::{
    judges::{self, Debate, Judge, JudgeError, OutroundGroup, OutroundPolicy, RankingMode},
    legacy_random::LegacyRandom,
    rooms::{Room, Tag, assign_rooms},
};
use sqlx::{MySqlConnection, QueryBuilder};

use crate::{
    App,
    auth::legacy_session::Actor,
    board::snapshot::{self as board_snapshot, Pairings, Snapshot},
    db::settings::Settings,
    staff::elimination_store::{Error, Stage, staff_actor},
    staff::pairing::lock_round,
};

#[derive(Clone, Copy)]
pub enum Assignment {
    Rooms,
    Judges,
}

const SETTINGS: &[&str] = &[
    "judge_pairing_mode",
    "outs_judge_pairing_mode",
    "outs_round_priority",
    "outround_judge_priority",
    "var_panel_size",
    "nov_panel_size",
    "enable_room_seeding",
];

pub async fn assign(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    selected: &[Stage],
    assignment: Assignment,
) -> Result<(), Error> {
    let mut db = app.db.begin().await?;
    lock_round(&mut db).await?;
    let user = staff_actor(&mut db, app, actor, headers).await?;
    let settings = Settings::load(&mut db, SETTINGS).await?;
    let before = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    let active: Vec<_> = selected
        .iter()
        .copied()
        .filter(|stage| before.values().any(|pairing| stage.matches(pairing)))
        .collect();
    if active.is_empty() {
        let resource = match assignment {
            Assignment::Judges => "judge",
            Assignment::Rooms => "room",
        };
        return Err(Error::Assignment(format!(
            "No valid outround scope selected for {resource} assignment."
        )));
    }
    let groups = groups(&mut db, &before, &active, &settings).await?;
    if groups.iter().all(|(_, debates)| debates.is_empty()) {
        return Ok(());
    }
    let label = active
        .iter()
        .map(|stage| format!("Ro{}-{}", stage.size, stage.division_name()))
        .collect::<Vec<_>>()
        .join(", ");
    let (event, kind, name) = match assignment {
        Assignment::Judges => (
            "staff elimination judge assignment",
            3,
            "Before Judge Assign",
        ),
        Assignment::Rooms => ("staff elimination room assignment", 5, "Before Room Assign"),
    };
    let backup = app
        .backups
        .start_named(
            &mut db,
            format!("{name} Round {label}"),
            kind,
            label.clone(),
        )
        .await
        .map_err(Error::Invalid)?;
    match assignment {
        Assignment::Judges => judge_assignments(&mut db, &groups, &settings, &before).await?,
        Assignment::Rooms => room_assignments(&mut db, &groups, &settings).await?,
    }
    let after = board_snapshot::capture(&mut db, Pairings::Outround).await?;
    board_snapshot::audit_pairings(&mut db, &before, &after, user, event).await?;
    let published = backup.finish().await.map_err(Error::Invalid)?;
    db.commit().await?;
    published.keep();
    Ok(())
}

async fn groups(
    db: &mut MySqlConnection,
    before: &BTreeMap<i32, Snapshot>,
    stages: &[Stage],
    settings: &Settings,
) -> Result<Vec<(Stage, Vec<Debate>)>, Error> {
    let seeds: BTreeMap<_, _> =
        sqlx::query_as::<_, (i32, i32)>("SELECT team_id, effective_seed FROM tab_breakingteam")
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
    let middle = settings.integer("outs_round_priority", 0) == 1;
    let mut groups = Vec::new();
    for &stage in stages {
        let mut group = Vec::new();
        for (&id, matchup) in before
            .iter()
            .filter(|(_, snapshot)| stage.matches(snapshot) && snapshot.victor == Some(0))
        {
            let gov = matchup.gov_team.as_ref().ok_or(Error::Missing)?.id;
            let opp = matchup.opp_team.as_ref().ok_or(Error::Missing)?.id;
            let [gov_seed, opp_seed] =
                [gov, opp].map(|id| seeds.get(&id).copied().unwrap_or(i32::MAX));
            let priority = if middle {
                gov_seed.max(opp_seed)
            } else {
                gov_seed.min(opp_seed)
            };
            group.push((
                priority,
                Debate {
                    id,
                    teams: [gov, opp],
                    strength: [0.0; 3],
                    bubble: false,
                },
            ));
        }
        group.sort_by_key(|(priority, debate)| (*priority, debate.id));
        groups.push((stage, group.into_iter().map(|(_, debate)| debate).collect()));
    }
    Ok(groups)
}

async fn judge_assignments(
    db: &mut MySqlConnection,
    groups: &[(Stage, Vec<Debate>)],
    settings: &Settings,
    snapshots: &BTreeMap<i32, Snapshot>,
) -> Result<(), Error> {
    let mut conflicts: HashMap<i32, std::collections::HashSet<i32>> = HashMap::new();
    for (judge, team) in sqlx::query_as::<_, (i32, i32)>(
        "SELECT s.judge_id, s.team_id FROM tab_scratch s JOIN tab_checkin c
         ON s.judge_id = c.judge_id AND c.round_number = 0
         UNION
         SELECT affiliations.judge_id, t.id FROM tab_judge_schools affiliations JOIN tab_team t
          ON affiliations.school_id IN (t.school_id, t.hybrid_school_id)
         JOIN tab_checkin c ON affiliations.judge_id = c.judge_id AND c.round_number = 0",
    )
    .fetch_all(&mut *db)
    .await?
    {
        conflicts.entry(judge).or_default().insert(team);
    }
    let judges: Vec<_> = sqlx::query_as::<_, (i32, i32)>(
        "SELECT j.id, CAST(j.`rank` * 100 AS SIGNED) FROM tab_judge j
         JOIN tab_checkin c ON j.id = c.judge_id AND c.round_number = 0 ORDER BY j.name, j.id",
    )
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|(id, rank)| Judge {
        id,
        rank,
        conflicts: conflicts.remove(&id).unwrap_or_default(),
        ..Judge::default()
    })
    .collect();
    let group_specs: Vec<(i32, usize, Vec<Debate>)> = groups
        .iter()
        .map(|(stage, debates)| {
            let key = if stage.division == 0 {
                "var_panel_size"
            } else {
                "nov_panel_size"
            };
            let panel_size = settings.integer(key, 3).clamp(0, 25) as usize;
            let owned_debates = debates
                .iter()
                .map(|debate| Debate {
                    id: debate.id,
                    teams: debate.teams,
                    strength: debate.strength,
                    bubble: debate.bubble,
                })
                .collect();
            (stage.division, panel_size, owned_debates)
        })
        .collect();
    let policy = OutroundPolicy {
        ranking: if settings.integer("judge_pairing_mode", 0) == 1 {
            RankingMode::Classic
        } else {
            RankingMode::Shared
        },
        snake: settings.integer("outs_judge_pairing_mode", 0) == 0,
        novice_chairs_first: settings.integer("outround_judge_priority", 0) == 1,
    };
    let ids: Vec<_> = groups
        .iter()
        .flat_map(|(_, debates)| debates.iter().map(|debate| debate.id))
        .collect();
    let assignments = crate::staff::pairing::run_tabulation_cpu(move || {
        let groups: Vec<_> = group_specs
            .iter()
            .map(|(division, panel_size, debates)| OutroundGroup {
                division: *division,
                panel_size: *panel_size,
                debates,
            })
            .collect();
        judges::assign_outrounds(&groups, &judges, &policy)
    })
    .await
    .map_err(|()| Error::Database)?
    .map_err(|issue| match issue {
        JudgeError::NoEligibleOutroundJudges => {
            Error::Assignment("Impossible to assign judges.".into())
        }
        JudgeError::UnfilledOutroundPanel(id) => snapshots
            .get(&id)
            .and_then(|round| {
                Some((
                    round.num_teams?,
                    &round.gov_team.as_ref()?.name,
                    &round.opp_team.as_ref()?.name,
                ))
            })
            .map_or(Error::Database, |(size, gov, opp)| {
                Error::Assignment(
                    format!("Could not find a judge for: Outround {size} between {gov} and {opp}")
                        .replace('\'', ""),
                )
            }),
        _ => Error::Database,
    })?;
    let mut remove = QueryBuilder::new("DELETE FROM tab_outround_judges WHERE outround_id IN (");
    let mut bind = remove.separated(", ");
    for &id in &ids {
        bind.push_bind(id);
    }
    remove.push(")").build().execute(&mut *db).await?;
    let mut clear = QueryBuilder::new("UPDATE tab_outround SET chair_id = NULL WHERE id IN (");
    let mut bind = clear.separated(", ");
    for &id in &ids {
        bind.push_bind(id);
    }
    clear.push(")").build().execute(&mut *db).await?;
    for chunk in assignments.chunks(250) {
        let mut update =
            QueryBuilder::<sqlx::MySql>::new("UPDATE tab_outround SET chair_id = CASE id ");
        for panel in chunk {
            update
                .push("WHEN ")
                .push_bind(panel.debate)
                .push(" THEN ")
                .push_bind(panel.chair)
                .push(" ");
        }
        update.push("END WHERE id IN (");
        let mut round_ids = update.separated(", ");
        for panel in chunk {
            round_ids.push_bind(panel.debate);
        }
        update.push(")").build().execute(&mut *db).await?;
    }
    let memberships: Vec<(i32, i32)> = assignments
        .iter()
        .flat_map(|panel| {
            std::iter::once(panel.chair)
                .chain(panel.wings.iter().copied())
                .map(move |judge| (panel.debate, judge))
        })
        .collect();
    for chunk in memberships.chunks(500) {
        let mut insert = QueryBuilder::<sqlx::MySql>::new(
            "INSERT INTO tab_outround_judges (outround_id, judge_id) ",
        );
        insert.push_values(chunk, |mut values, &(debate, judge)| {
            values.push_bind(debate).push_bind(judge);
        });
        insert.build().execute(&mut *db).await?;
    }
    if !assignments.is_empty() {
        let mut audit = QueryBuilder::<sqlx::MySql>::new(
            "INSERT INTO tab_auditevent (object_id, event_type, created_at, object_repr, changes, note, content_type_id)
             SELECT r.id, 'judges_paired', UTC_TIMESTAMP(6), CONCAT('Outround ', r.num_teams, ' between ', g.name, ' and ', o.name),
                    JSON_OBJECT(), '', ct.id FROM tab_outround r JOIN tab_team g ON g.id = r.gov_team_id
              JOIN tab_team o ON o.id = r.opp_team_id JOIN django_content_type ct ON ct.app_label = 'tab' AND ct.model = 'outround'
             WHERE r.id IN (",
        );
        let mut audit_ids = audit.separated(", ");
        for panel in &assignments {
            audit_ids.push_bind(panel.debate);
        }
        audit.push(")").build().execute(&mut *db).await?;
    }
    Ok(())
}

async fn room_assignments(
    db: &mut MySqlConnection,
    groups: &[(Stage, Vec<Debate>)],
    settings: &Settings,
) -> Result<(), Error> {
    let mut active: Vec<_> = groups.iter().flat_map(|(_, debates)| debates).collect();
    let seeding = settings.flag("enable_room_seeding", false);
    if !seeding {
        let mut seed = [0; 8];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| Error::Database)?;
        LegacyRandom::seeded(u64::from_ne_bytes(seed)).shuffle(&mut active);
    }
    let available = sqlx::query_as::<_, (i32, i32)>(
        "SELECT r.id, CAST(r.`rank` * 100 AS SIGNED) FROM tab_room r JOIN tab_roomcheckin c
         ON c.room_id = r.id AND c.round_number = 0 ORDER BY r.`rank` DESC, r.id",
    )
    .fetch_all(&mut *db)
    .await?;
    let mut room_tags: HashMap<i32, Vec<i64>> = HashMap::new();
    for (room, tag) in
        sqlx::query_as::<_, (i32, i32)>("SELECT room_id, roomtag_id FROM tab_room_tags")
            .fetch_all(&mut *db)
            .await?
    {
        room_tags.entry(room).or_default().push(i64::from(tag));
    }
    let mut needed: BTreeMap<i32, BTreeSet<(i32, i32)>> = BTreeMap::new();
    for (id, tag, priority) in sqlx::query_as::<_, (i32, i32, i32)>(
        "SELECT r.id, t.id, CAST(t.priority * 100 AS SIGNED) FROM tab_outround r
         JOIN tab_team_required_room_tags x ON x.team_id IN (r.gov_team_id, r.opp_team_id)
         JOIN tab_roomtag t ON t.id = x.roomtag_id WHERE r.victor = 0
         UNION
         SELECT r.id, t.id, CAST(t.priority * 100 AS SIGNED) FROM tab_outround r
         JOIN tab_outround_judges j ON j.outround_id = r.id JOIN tab_judge_required_room_tags x ON x.judge_id = j.judge_id
         JOIN tab_roomtag t ON t.id = x.roomtag_id WHERE r.victor = 0",
    ).fetch_all(&mut *db).await? { needed.entry(id).or_default().insert((tag, priority)); }
    if active.len() > available.len() {
        return Err(Error::Assignment(format!(
            "Not enough rooms. Found {} rounds and only {} rooms",
            active.len(),
            available.len()
        )));
    }
    let active_ids: Vec<i32> = active.iter().map(|debate| debate.id).collect();
    let requirements: Vec<Vec<Tag>> = active_ids
        .iter()
        .map(|debate_id| {
            needed
                .get(debate_id)
                .into_iter()
                .flatten()
                .map(|&(id, priority_hundredths)| Tag {
                    id: i64::from(id),
                    priority_hundredths,
                })
                .collect()
        })
        .collect();
    let available_clone = available.clone();
    let plan = crate::staff::pairing::run_tabulation_cpu(move || {
        let rooms: Vec<_> = available_clone
            .iter()
            .map(|&(id, rank_hundredths)| Room {
                rank_hundredths,
                tags: room_tags.get(&id).map_or(&[], Vec::as_slice),
            })
            .collect();
        let required: Vec<_> = requirements.iter().map(Vec::as_slice).collect();
        assign_rooms(&required, &rooms, seeding)
    })
    .await
    .map_err(|()| Error::Database)?
    .map_err(|_| Error::Database)?;
    let updates: Vec<(i32, i32)> = active_ids
        .into_iter()
        .zip(plan)
        .map(|(debate_id, room)| (debate_id, available[room].0))
        .collect();
    for chunk in updates.chunks(250) {
        let mut update =
            QueryBuilder::<sqlx::MySql>::new("UPDATE tab_outround SET room_id = CASE id ");
        for &(debate_id, room_id) in chunk {
            update
                .push("WHEN ")
                .push_bind(debate_id)
                .push(" THEN ")
                .push_bind(room_id)
                .push(" ");
        }
        update.push("END WHERE id IN (");
        let mut ids = update.separated(", ");
        for &(debate_id, _) in chunk {
            ids.push_bind(debate_id);
        }
        update.push(")").build().execute(&mut *db).await?;
    }
    Ok(())
}
