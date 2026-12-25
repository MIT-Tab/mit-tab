use std::{collections::HashMap, future::poll_fn};

use mittab_tabulation::{
    ballots::ScoringPolicy,
    judges::{Debate, InroundPolicy, Judge, Panel, RankingMode, WingMode, assign_inround},
    rankings::Stat,
};
use sqlx::{AssertSqlSafe, Either, FromRow, MySql, MySqlConnection, QueryBuilder};

use crate::{
    db::settings::Settings,
    db::tournament_data::TournamentData,
    staff::pairing::{ChangeError, run_tabulation_cpu},
};

pub async fn plan(
    db: &mut MySqlConnection,
    settings: &Settings,
    round: i32,
) -> Result<Vec<Panel>, ChangeError> {
    let batch_sql = format!(
        "SELECT STRAIGHT_JOIN r.id, r.gov_team_id, r.opp_team_id, g.seed, o.seed FROM tab_round r
         JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         WHERE r.round_number = {round} ORDER BY r.id;
         SELECT j.id, CAST(j.rank * 100 AS SIGNED), j.wing_only, j.request_wing, j.no_wings
           FROM tab_judge j JOIN tab_checkin c ON c.judge_id = j.id
           WHERE c.round_number = {round} ORDER BY j.name, j.id;
         SELECT s.judge_id, s.team_id FROM tab_scratch s
         JOIN tab_checkin c ON c.judge_id = s.judge_id WHERE c.round_number = {round}
         UNION
         SELECT s.judge_id, t.id FROM tab_judge_schools s
         JOIN tab_checkin c ON c.judge_id = s.judge_id
         JOIN tab_team t ON s.school_id IN (t.school_id, t.hybrid_school_id)
         WHERE c.round_number = {round};
         SELECT j.judge_id, r.gov_team_id, r.opp_team_id, r.chair_id, r.round_number FROM tab_round_judges j
         JOIN tab_round r ON r.id = j.round_id JOIN tab_checkin c ON c.judge_id = j.judge_id
         WHERE c.round_number = {round} AND r.round_number <> {round};"
    );

    let mut rows: Vec<(i32, i32, i32, i32, i32)> = Vec::new();
    let mut judges: Vec<Judge> = Vec::new();
    let mut conflicts: Vec<(i32, i32)> = Vec::new();
    let mut rejudges: Vec<(i32, i32, i32, Option<i32>, i32)> = Vec::new();
    {
        let mut stream = sqlx::raw_sql(AssertSqlSafe(batch_sql)).fetch_many(&mut *db);
        let mut set = 0usize;
        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let Either::Right(row) = item? else {
                set += 1;
                continue;
            };
            match set {
                0 => rows.push(FromRow::from_row(&row)?),
                1 => {
                    let (id, rank, wing_only, request_wing, no_wings): (
                        i32,
                        i32,
                        bool,
                        bool,
                        bool,
                    ) = FromRow::from_row(&row)?;
                    judges.push(Judge {
                        id,
                        rank,
                        wing_only,
                        request_wing,
                        no_wings,
                        ..Judge::default()
                    });
                }
                2 => conflicts.push(FromRow::from_row(&row)?),
                3 => rejudges.push(FromRow::from_row(&row)?),
                _ => {}
            }
        }
    }

    let scores = if round > 1 {
        let data = TournamentData::load(db).await?;
        data.scores_by_team(ScoringPolicy {
            current_round: settings.integer("cur_round", 1),
            lenient_late_through: settings.integer("lenient_late", 0),
        })
        .map_err(ChangeError::Conflict)?
    } else {
        HashMap::new()
    };
    let debates: Vec<_> = rows
        .into_iter()
        .map(|(id, gov, opp, gov_seed, opp_seed)| {
            let teams = [gov, opp];
            if round == 1 {
                Debate {
                    id,
                    teams,
                    bubble: false,
                    strength: [
                        f64::from(gov_seed.max(opp_seed)),
                        f64::from(gov_seed.min(opp_seed)),
                        0.0,
                    ],
                }
            } else {
                let govt = &scores[&i64::from(gov)];
                let opp = &scores[&i64::from(opp)];
                let [gov_wins, opp_wins] = [govt.get(Stat::Wins), opp.get(Stat::Wins)];
                let [gov_speaks, opp_speaks] = [govt.get(Stat::Speaks), opp.get(Stat::Speaks)];
                Debate {
                    id,
                    teams,
                    bubble: is_bubble(round, [gov_wins, opp_wins]),
                    strength: [
                        gov_wins.max(opp_wins),
                        gov_speaks.max(opp_speaks),
                        gov_speaks.min(opp_speaks),
                    ],
                }
            }
        })
        .collect();

    let indices: HashMap<_, _> = judges
        .iter()
        .enumerate()
        .map(|(index, judge)| (judge.id, index))
        .collect();
    for (judge, team) in conflicts {
        judges[indices[&judge]].conflicts.insert(team);
    }
    for (judge_id, gov, opp, chair, prior_round) in rejudges {
        let judge = &mut judges[indices[&judge_id]];
        for team in [gov, opp] {
            *judge.rejudges.entry(team).or_default() += 1;
        }
        if prior_round < round
            && let Some(chair) = chair.filter(|&chair| chair != judge_id)
        {
            *judge.chaired_by.entry(chair).or_default() += 1;
        }
    }

    let policy = InroundPolicy {
        ranking: if settings.integer("judge_pairing_mode", 0) == 1 {
            RankingMode::Classic
        } else {
            RankingMode::Shared
        },
        assign_wings: settings.flag("pair_wings", true),
        wings: match settings.integer("wing_pairing_mode", 0) {
            0 => WingMode::HelpChairs,
            2 => WingMode::Random,
            _ => WingMode::Learning,
        },
        prioritize_bubbles: settings.integer("inround_round_priority", 0) == 1,
        allow_rejudges: settings.flag("allow_rejudges", false),
        rejudge_penalty: settings.integer("rejudge_penalty", 100),
        repeat_wing_penalty: settings.integer("repeat_wing_penalty", 10),
    };
    run_tabulation_cpu(move || assign_inround(&debates, &judges, &policy))
        .await
        .map_err(|()| ChangeError::Storage)?
        .map_err(|_| ChangeError::Conflict("Could not assign an eligible chair to every debate. Check judge availability and conflicts."))
}

/// "Bubble Rounds" priority: exactly one team has exactly one loss going into
/// `round`. Teams have debated `round - 1` times before it, byes included.
fn is_bubble(round: i32, wins: [f64; 2]) -> bool {
    let debated = f64::from(round - 1);
    let [gov_one_loss, opp_one_loss] = wins.map(|team_wins| debated - team_wins == 1.0);
    gov_one_loss != opp_one_loss
}

pub async fn save(
    db: &mut MySqlConnection,
    round: i32,
    panels: Vec<Panel>,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DELETE j FROM tab_round_judges j JOIN tab_round r ON r.id = j.round_id WHERE r.round_number = {round};
         DELETE j FROM tab_manualjudgeassignment j JOIN tab_round r ON r.id = j.round_id WHERE r.round_number = {round};"
    )))
    .execute(&mut *db)
    .await?;
    for chunk in panels.chunks(250) {
        let mut update = QueryBuilder::<MySql>::new("UPDATE tab_round SET chair_id = CASE id ");
        for panel in chunk {
            update
                .push("WHEN ")
                .push_bind(panel.debate)
                .push(" THEN ")
                .push_bind(panel.chair)
                .push(" ");
        }
        update.push("END WHERE id IN (");
        let mut ids = update.separated(", ");
        for panel in chunk {
            ids.push_bind(panel.debate);
        }
        update.push(")").build().execute(&mut *db).await?;
    }
    let memberships: Vec<(i32, i32)> = panels
        .into_iter()
        .flat_map(|panel| {
            std::iter::once(panel.chair)
                .chain(panel.wings)
                .map(move |judge| (panel.debate, judge))
        })
        .collect();
    for chunk in memberships.chunks(500) {
        let mut insert =
            QueryBuilder::<MySql>::new("INSERT INTO tab_round_judges (round_id, judge_id) ");
        insert.push_values(chunk, |mut values, &(debate, judge)| {
            values.push_bind(debate).push_bind(judge);
        });
        insert.build().execute(&mut *db).await?;
    }
    sqlx::query(
        "INSERT INTO tab_auditevent (object_id, event_type, created_at, object_repr, changes, note, content_type_id)
         SELECT STRAIGHT_JOIN r.id, 'judges_paired', UTC_TIMESTAMP(6), CONCAT('Round ', r.round_number, ' between ', g.name, ' and ', o.name),
              JSON_OBJECT(), '', ct.id
         FROM tab_round r JOIN tab_team g ON g.id = r.gov_team_id JOIN tab_team o ON o.id = r.opp_team_id
         JOIN django_content_type ct ON ct.app_label = 'tab' AND ct.model = 'round'
         WHERE r.round_number = ?",
    ).bind(round).execute(db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_bubble;

    #[test]
    fn bubble_flags_debates_where_exactly_one_team_has_one_loss() {
        // Round 5: teams have debated four times.
        assert!(is_bubble(5, [3.0, 2.0]));
        assert!(is_bubble(5, [4.0, 3.0]));
        assert!(!is_bubble(5, [4.0, 4.0]));
        assert!(!is_bubble(5, [3.0, 3.0]));
        assert!(!is_bubble(5, [2.0, 1.0]));
        // Round 2: one debate so far, so only 0-1 teams have one loss.
        assert!(is_bubble(2, [0.0, 1.0]));
        assert!(!is_bubble(2, [1.0, 1.0]));
        assert!(!is_bubble(2, [0.0, 0.0]));
    }
}
