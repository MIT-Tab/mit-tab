use std::{collections::BTreeMap, future::poll_fn};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use sqlx::{AssertSqlSafe, Either, FromRow, MySqlConnection, Row};

use crate::db::settings::Settings;

pub const VISIBILITY_KEYS: &[&str] = &["var_teams_visible", "nov_teams_visible"];
pub type PublishedPlacements = [BTreeMap<i32, i32>; 2];

// Callers take the tournament round lock before the first consistent read in
// their transaction. A stage lock alone cannot make an older snapshot current.
pub async fn refresh_placements(
    db: &mut MySqlConnection,
    settings: &Settings,
) -> Result<PublishedPlacements, sqlx::Error> {
    save_placements(db, settings, None).await
}

pub async fn refresh_division(
    db: &mut MySqlConnection,
    settings: &Settings,
    division: i32,
) -> Result<(), sqlx::Error> {
    save_placements(db, settings, Some(division)).await?;
    Ok(())
}

async fn save_placements(
    db: &mut MySqlConnection,
    settings: &Settings,
    division: Option<i32>,
) -> Result<PublishedPlacements, sqlx::Error> {
    let var_vis = settings.integer(VISIBILITY_KEYS[0], 256);
    let nov_vis = settings.integer(VISIBILITY_KEYS[1], 256);
    let div_clause = match division {
        Some(d) => format!(" AND type_of_round = {d}"),
        None => String::new(),
    };
    let batch_sql = format!(
        "SELECT id, type_of_round, num_teams FROM tab_publishedoutroundstage
         WHERE type_of_round IN (0, 1);
         SELECT stage_id, team_id, place FROM tab_publishedteamplacement;
         SELECT type_of_round, num_teams, gov_team_id, opp_team_id, victor FROM tab_outround
         WHERE ((type_of_round = 0 AND num_teams >= {var_vis})
             OR (type_of_round = 1 AND num_teams >= {nov_vis})){div_clause}
         ORDER BY id;
         SELECT type_of_team, team_id FROM tab_breakingteam ORDER BY seed, id;"
    );

    let mut stage_ids: BTreeMap<(i32, i32), i32> = BTreeMap::new();
    let mut stage_meta: BTreeMap<i32, (i32, i32)> = BTreeMap::new();
    let mut existing_by_stage: BTreeMap<i32, BTreeMap<i32, i32>> = BTreeMap::new();
    let mut opening_size = [0; 2];
    let mut released: BTreeMap<(i32, i32), BTreeMap<i32, i32>> = BTreeMap::new();
    let mut breaking_by_div: [Vec<i32>; 2] = [Vec::new(), Vec::new()];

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
                    let (id, div, size): (i32, i32, u32) = FromRow::from_row(&row)?;
                    let size = size as i32;
                    stage_ids.insert((div, size), id);
                    stage_meta.insert(id, (div, size));
                    let slot = &mut opening_size[div as usize];
                    *slot = (*slot).max(size);
                }
                1 => {
                    let (stage_id, team_id, place): (i32, i32, u32) = FromRow::from_row(&row)?;
                    existing_by_stage
                        .entry(stage_id)
                        .or_default()
                        .insert(team_id, place as i32);
                }
                2 => {
                    let (div, size, government, opposition, outcome): (i32, i32, i32, i32, i32) =
                        FromRow::from_row(&row)?;
                    if (0..=1).contains(&div) {
                        let slot = &mut opening_size[div as usize];
                        *slot = (*slot).max(size);
                        let placements = released.entry((div, size)).or_default();
                        let winner = match outcome {
                            1 | 3 => Some(government),
                            2 | 4 => Some(opposition),
                            _ => None,
                        };
                        for team in [government, opposition] {
                            let place = if winner == Some(team) {
                                winning_floor(size)
                            } else {
                                size.div_euclid(2) + 1
                            };
                            placements.insert(team, place);
                        }
                    }
                }
                3 => {
                    let (div, team_id): (i32, i32) = FromRow::from_row(&row)?;
                    if (0..=1).contains(&div) {
                        breaking_by_div[div as usize].push(team_id);
                    }
                }
                _ => {}
            }
        }
    }

    let mut mutated = false;
    for ((div, size), mut placements) in released {
        if size == opening_size[div as usize] {
            let breaking_teams = &breaking_by_div[div as usize];
            let bye_count = (size as usize).saturating_sub(breaking_teams.len());
            for &team in breaking_teams.iter().take(bye_count) {
                placements.entry(team).or_insert(winning_floor(size));
            }
        }
        // Fast path: if the published stage already exists with identical placements, skip writes and locks.
        if let Some(&stage_id) = stage_ids.get(&(div, size)) {
            let existing = existing_by_stage.get(&stage_id);
            let matches = match existing {
                Some(map) => *map == placements,
                None => placements.is_empty(),
            };
            if matches {
                continue;
            }
        }
        replace_stage(db, div, size, placements).await?;
        mutated = true;
    }

    if !mutated {
        let mut published = [BTreeMap::new(), BTreeMap::new()];
        for (stage_id, placements) in existing_by_stage {
            if let Some(&(div, _)) = stage_meta.get(&stage_id) {
                let target = &mut published[div as usize];
                for (team, place) in placements {
                    target
                        .entry(team)
                        .and_modify(|cur: &mut i32| *cur = (*cur).min(place))
                        .or_insert(place);
                }
            }
        }
        return Ok(published);
    }

    let mut published = [BTreeMap::new(), BTreeMap::new()];
    for (div, team, place) in sqlx::query_as::<_, (i32, i32, u32)>(
        "SELECT stage.type_of_round, placement.team_id, MIN(placement.place)
         FROM tab_publishedteamplacement placement
         JOIN tab_publishedoutroundstage stage ON stage.id = placement.stage_id
         WHERE stage.type_of_round IN (0, 1)
         GROUP BY stage.type_of_round, placement.team_id",
    )
    .fetch_all(db)
    .await?
    {
        published[div as usize].insert(team, place as i32);
    }
    Ok(published)
}

fn winning_floor(size: i32) -> i32 {
    if size <= 2 { 1 } else { size.div_euclid(4) + 1 }
}

async fn replace_stage(
    db: &mut MySqlConnection,
    division: i32,
    size: i32,
    placements: BTreeMap<i32, i32>,
) -> Result<(), sqlx::Error> {
    // A unique key serializes even the first publication of a stage. Keep the
    // lock through the replacement and apply the same order in every refresh.
    let setup_sql = format!(
        "INSERT INTO tab_publishedoutroundstage (type_of_round, num_teams) VALUES ({division}, {size})
         ON DUPLICATE KEY UPDATE id = id;
         SELECT id FROM tab_publishedoutroundstage WHERE type_of_round = {division} AND num_teams = {size} FOR UPDATE;"
    );
    let mut stage: Option<i32> = None;
    {
        let mut stream = sqlx::raw_sql(AssertSqlSafe(setup_sql)).fetch_many(&mut *db);
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            if let Either::Right(row) = item? {
                stage = Some(row.try_get(0)?);
            }
        }
    }
    let stage = stage.ok_or_else(|| sqlx::Error::Protocol("Missing published stage".into()))?;
    let existing: BTreeMap<_, _> = sqlx::raw_sql(AssertSqlSafe(format!(
        "SELECT team_id, place FROM tab_publishedteamplacement WHERE stage_id = {stage} FOR UPDATE"
    )))
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|row| {
        let (team, place): (i32, u32) = FromRow::from_row(&row)?;
        Ok((team, place as i32))
    })
    .collect::<Result<BTreeMap<_, _>, sqlx::Error>>()?;
    if existing == placements {
        return Ok(());
    }

    let mut write_sql = format!("DELETE FROM tab_publishedteamplacement WHERE stage_id = {stage};");
    if !placements.is_empty() {
        use std::fmt::Write as _;
        write_sql
            .push_str(" INSERT INTO tab_publishedteamplacement (stage_id, team_id, place) VALUES ");
        for (idx, (team, place)) in placements.into_iter().enumerate() {
            if idx > 0 {
                write_sql.push(',');
            }
            let _ = write!(write_sql, "({stage},{team},{place})");
        }
        write_sql.push(';');
    }
    sqlx::raw_sql(AssertSqlSafe(write_sql)).execute(db).await?;
    Ok(())
}

pub async fn completion_time(
    db: &mut MySqlConnection,
    settings: &Settings,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    let final_round = settings.integer("tot_rounds", 0);
    if final_round < 1 {
        return Ok(None);
    }
    const COMPLETE: &str = "
        SELECT IF(COUNT(*) > 0 AND
           COUNT(CASE WHEN victor <> 0 AND result_entered_at IS NOT NULL THEN 1 END) = COUNT(*),
           MAX(result_entered_at), NULL)
        FROM tab_round WHERE round_number = ?
    ";
    let completed = sqlx::query_scalar::<_, Option<NaiveDateTime>>(COMPLETE)
        .bind(final_round)
        .fetch_one(db)
        .await?;
    Ok(completed.map(|value| value.and_utc()))
}

pub fn speakers_released(
    placements: &PublishedPlacements,
    completed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    placements.iter().any(|division| !division.is_empty())
        || completed_at
            .is_some_and(|completed| now.signed_duration_since(completed) >= TimeDelta::hours(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_requires_three_hours_or_public_placements() {
        let mut placements = [BTreeMap::new(), BTreeMap::new()];
        let completed = DateTime::from_timestamp(1_752_000_000, 0).unwrap();
        let boundary = completed + TimeDelta::hours(3);
        assert!(!speakers_released(
            &placements,
            Some(completed),
            boundary - TimeDelta::microseconds(1)
        ));
        assert!(speakers_released(&placements, Some(completed), boundary));
        assert!(!speakers_released(&placements, None, boundary));
        placements[1].insert(1, 5);
        assert!(speakers_released(&placements, None, completed));
    }
}
