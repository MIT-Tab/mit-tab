use std::{collections::BTreeMap, future::poll_fn};

use serde::Serialize;
use serde_json::json;
use sqlx::{AssertSqlSafe, Either, FromRow, MySql, MySqlConnection, QueryBuilder};

#[derive(PartialEq, Serialize)]
struct Identity {
    id: i32,
    name: String,
}

#[derive(PartialEq, Serialize)]
struct Score {
    debater: i32,
    role: Option<String>,
    name: String,
    speaks: String,
    ranks: String,
}

#[derive(PartialEq, Serialize)]
pub struct Snapshot {
    round_number: i32,
    gov_team: Identity,
    opp_team: Identity,
    room: Option<Identity>,
    judges: Vec<Identity>,
    chair: Option<i32>,
    victor: i32,
    scores: Vec<Score>,
}

type RoundRow = (
    i32,
    i32,
    String,
    i32,
    String,
    Option<i32>,
    Option<String>,
    Option<i32>,
    i32,
);

pub async fn capture(
    db: &mut MySqlConnection,
    number: i32,
) -> Result<BTreeMap<i32, Snapshot>, sqlx::Error> {
    capture_scope(db, number, None).await
}

pub async fn capture_one(
    db: &mut MySqlConnection,
    number: i32,
    id: i32,
) -> Result<BTreeMap<i32, Snapshot>, sqlx::Error> {
    capture_scope(db, number, Some(id)).await
}

async fn capture_scope(
    db: &mut MySqlConnection,
    number: i32,
    id: Option<i32>,
) -> Result<BTreeMap<i32, Snapshot>, sqlx::Error> {
    let filter = match id {
        Some(round_id) => format!("r.round_number = {number} AND r.id = {round_id}"),
        None => format!("r.round_number = {number}"),
    };
    let batch_sql = format!(
        "SELECT STRAIGHT_JOIN r.id, r.gov_team_id, g.name, r.opp_team_id, o.name, r.room_id, m.name, r.chair_id, r.victor
         FROM tab_round r JOIN tab_team g ON g.id = r.gov_team_id
         JOIN tab_team o ON o.id = r.opp_team_id
         LEFT JOIN tab_room m ON m.id = r.room_id WHERE {filter} ORDER BY r.id;
         SELECT r.id, j.id, j.name FROM tab_round r
         JOIN tab_round_judges x ON x.round_id = r.id JOIN tab_judge j ON j.id = x.judge_id
         WHERE {filter} ORDER BY j.name, j.id;
         SELECT r.id, d.id, s.debater_role, d.name, CAST(s.speaks AS CHAR), CAST(s.ranks AS CHAR)
         FROM tab_round r JOIN tab_roundstats s ON s.round_id = r.id JOIN tab_debater d ON d.id = s.debater_id
         WHERE {filter} ORDER BY s.debater_role, s.id;"
    );

    let mut rounds = BTreeMap::new();
    let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(db);
    let mut set = 0usize;
    while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        let Either::Right(row) = item? else {
            set += 1;
            continue;
        };
        match set {
            0 => {
                let (id, gov, gov_name, opp, opp_name, room, room_name, chair, victor): RoundRow =
                    FromRow::from_row(&row)?;
                rounds.insert(
                    id,
                    Snapshot {
                        round_number: number,
                        gov_team: Identity {
                            id: gov,
                            name: gov_name,
                        },
                        opp_team: Identity {
                            id: opp,
                            name: opp_name,
                        },
                        room: room.zip(room_name).map(|(id, name)| Identity { id, name }),
                        judges: Vec::new(),
                        chair,
                        victor,
                        scores: Vec::new(),
                    },
                );
            }
            1 => {
                let (round, id, name): (i32, i32, String) = FromRow::from_row(&row)?;
                if let Some(snapshot) = rounds.get_mut(&round) {
                    snapshot.judges.push(Identity { id, name });
                }
            }
            2 => {
                let (round, debater, role, name, speaks, ranks): (
                    i32,
                    i32,
                    Option<String>,
                    String,
                    String,
                    String,
                ) = FromRow::from_row(&row)?;
                if let Some(snapshot) = rounds.get_mut(&round) {
                    snapshot.scores.push(Score {
                        debater,
                        role,
                        name,
                        speaks,
                        ranks,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(rounds)
}

pub async fn record(
    db: &mut MySqlConnection,
    before: &BTreeMap<i32, Snapshot>,
    after: &BTreeMap<i32, Snapshot>,
    user: i32,
    source: &'static str,
) -> Result<(), sqlx::Error> {
    let mut rows: Vec<(i32, &'static str, String, String)> = Vec::new();
    let events = before
        .keys()
        .chain(after.keys().filter(|id| !before.contains_key(id)));
    for &id in events {
        let old = before.get(&id);
        let new = after.get(&id);
        if old == new {
            continue;
        }
        let reference = new.or(old).expect("audit event snapshot");
        let object = if source == "admin deletion" && new.is_none() {
            format!("Round {id}")
        } else {
            format!(
                "Round {} between {} and {}",
                reference.round_number, reference.gov_team.name, reference.opp_team.name
            )
        };
        let changes = json!({ "public": { "before": old, "after": new, "source": source } });
        rows.push((
            id,
            if old.is_none() { "create" } else { "edit" },
            object,
            changes.to_string(),
        ));
    }
    if rows.is_empty() {
        return Ok(());
    }
    let content_type_id: i32 = sqlx::query_scalar(
        "SELECT id FROM django_content_type WHERE app_label = 'tab' AND model = 'round'",
    )
    .fetch_one(&mut *db)
    .await?;
    for chunk in rows.chunks(200) {
        let mut insert = QueryBuilder::<MySql>::new(
            "INSERT INTO tab_auditevent \
             (object_id, event_type, created_at, object_repr, changes, note, content_type_id, user_id) ",
        );
        insert.push_values(chunk, |mut values, (id, event_type, object, changes)| {
            values
                .push_bind(*id)
                .push_bind(*event_type)
                .push("UTC_TIMESTAMP(6)")
                .push_bind(object)
                .push_bind(changes)
                .push_bind("")
                .push_bind(content_type_id)
                .push_bind(user);
        });
        insert.build().execute(&mut *db).await?;
    }
    Ok(())
}
