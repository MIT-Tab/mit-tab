pub type TeamId = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Government,
    Opposition,
    GovernmentByForfeit,
    OppositionByForfeit,
    BothLose,
    BothWin,
}

#[derive(Debug)]
pub struct Round {
    pub id: i64,
    pub number: i32,
    pub government: TeamId,
    pub opposition: TeamId,
    pub outcome: Outcome,
}

impl Round {
    pub fn winning_sides(&self) -> (bool, bool) {
        match self.outcome {
            Outcome::Government | Outcome::GovernmentByForfeit => (true, false),
            Outcome::Opposition | Outcome::OppositionByForfeit => (false, true),
            Outcome::BothWin => (true, true),
            Outcome::Pending | Outcome::BothLose => (false, false),
        }
    }

    fn forfeit(&self, team: Option<TeamId>) -> Option<bool> {
        let team = team?;
        let is_government = team == self.government;
        let is_opposition = team == self.opposition;
        if !is_government && !is_opposition {
            return None;
        }
        match self.outcome {
            Outcome::BothWin => Some(true),
            Outcome::GovernmentByForfeit => Some(is_government),
            Outcome::OppositionByForfeit => Some(is_opposition),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RoundFilter {
    pub exclude: Option<i32>,
    pub through: Option<i32>,
}

impl RoundFilter {
    pub fn includes(self, number: i32) -> bool {
        self.exclude != Some(number) && self.through.is_none_or(|end| number <= end)
    }
}

#[derive(Debug)]
pub struct TeamAttendance<'a> {
    pub id: TeamId,
    pub byes: &'a [i32],
    pub no_shows: &'a [i32],
}

#[derive(Clone, Copy, Debug)]
pub struct Ballot<'a> {
    pub round: &'a Round,
    pub speaks: f64,
    pub ranks: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct ScoringPolicy {
    pub current_round: i32,
    pub lenient_late_through: i32,
}

#[derive(Debug, Default, PartialEq)]
pub struct SpeakerPoints {
    pub speaks: Vec<f64>,
    pub ranks: Vec<f64>,
}

pub fn speaker_points(
    ballots: &[Ballot<'_>],
    team: Option<&TeamAttendance<'_>>,
    policy: ScoringPolicy,
    filter: RoundFilter,
    average_ironmen: bool,
) -> Option<SpeakerPoints> {
    if ballots
        .iter()
        .any(|ballot| !ballot.speaks.is_finite() || !ballot.ranks.is_finite())
    {
        return None;
    }

    // Group ballots by round number without allocating a BTreeMap node per round.
    // A typical tournament has 5-8 rounds, so a tiny flat Vec is much faster and
    // preserves identical grouping and order for all round numbers.
    let mut groups: Vec<(i32, usize, usize)> = Vec::new();
    let mut ordered: Vec<Ballot<'_>> = Vec::new();
    let mut single_slot: [Option<Ballot<'_>>; 16] = [None; 16];
    let mut fast_path = true;
    for &ballot in ballots {
        let num = ballot.round.number;
        if (1..=16).contains(&num) {
            let slot = &mut single_slot[(num - 1) as usize];
            if slot.is_none() {
                *slot = Some(ballot);
                continue;
            }
        }
        fast_path = false;
        break;
    }

    let team_id = team.map(|team| team.id);
    let end = filter
        .through
        .unwrap_or(policy.current_round.saturating_sub(1));

    if fast_path {
        let mut speaks_sum = 0.0;
        let mut ranks_sum = 0.0;
        let mut count = 0_i32;
        for (idx, slot) in single_slot.iter().enumerate() {
            let number = (idx + 1) as i32;
            if number < policy.current_round
                && let Some(ballot) = slot
                && ballot.round.forfeit(team_id).is_none()
            {
                speaks_sum += ballot.speaks;
                ranks_sum += ballot.ranks;
                count += 1;
            }
        }
        let averages = if count == 0 {
            (0.0, 0.0)
        } else {
            (speaks_sum / f64::from(count), ranks_sum / f64::from(count))
        };
        let cap = end.max(0) as usize;
        let mut points = SpeakerPoints {
            speaks: Vec::with_capacity(cap),
            ranks: Vec::with_capacity(cap),
        };
        for number in 1..=end {
            let entry = if (1..=16).contains(&number) && filter.includes(number) {
                single_slot[(number - 1) as usize]
            } else {
                None
            };
            if let Some(ballot) = entry {
                let forfeit = ballot.round.forfeit(team_id);
                match forfeit {
                    Some(true) => {
                        points.ranks.push(averages.1);
                        points.speaks.push(averages.0);
                    }
                    Some(false) => {
                        points.ranks.push(3.5);
                        points.speaks.push(0.0);
                    }
                    None => {
                        points.ranks.push(ballot.ranks);
                        points.speaks.push(ballot.speaks);
                    }
                }
                continue;
            }
            push_missing_round(&mut points, team, number, policy, averages);
        }
        return Some(points);
    }

    // General path (multiple ballots in one round or round numbers outside 1..=16).
    ordered.extend_from_slice(ballots);
    ordered.sort_by_key(|ballot| ballot.round.number);
    let mut start = 0;
    while start < ordered.len() {
        let num = ordered[start].round.number;
        let mut stop = start + 1;
        while stop < ordered.len() && ordered[stop].round.number == num {
            stop += 1;
        }
        groups.push((num, start, stop));
        start = stop;
    }

    // Historical standings use the same averages as current standings.
    let averages = real_ballot_averages(&groups, &ordered, team_id, policy.current_round);
    let cap = end.max(0) as usize;
    let mut points = SpeakerPoints {
        speaks: Vec::with_capacity(cap),
        ranks: Vec::with_capacity(cap),
    };
    let mut speaks_scratch: Vec<Ballot<'_>> = Vec::new();
    for number in 1..=end {
        let found = if filter.includes(number) {
            groups
                .binary_search_by_key(&number, |&(n, _, _)| n)
                .ok()
                .map(|idx| {
                    let (_, s, e) = groups[idx];
                    &ordered[s..e]
                })
        } else {
            None
        };
        if let Some(entries) = found {
            let first = entries[0].round;
            let forfeit = first.forfeit(team_id);
            append_metric(
                &mut points.ranks,
                entries.iter().map(|entry| entry.ranks),
                forfeit,
                averages.1,
                3.5,
                average_ironmen,
            );

            // Legacy imports can contain ballots for two distinct debates in
            // a round. Speaks use the highest entry, while ranks use all entries.
            speaks_scratch.clear();
            speaks_scratch.extend_from_slice(entries);
            speaks_scratch.sort_by(|left, right| {
                right
                    .speaks
                    .partial_cmp(&left.speaks)
                    .expect("finite speaks")
            });
            let best = speaks_scratch[0].round;
            if speaks_scratch.iter().any(|entry| entry.round.id != best.id) {
                speaks_scratch.truncate(1);
            }
            append_metric(
                &mut points.speaks,
                speaks_scratch.iter().map(|entry| entry.speaks),
                best.forfeit(team_id),
                averages.0,
                0.0,
                average_ironmen,
            );
            continue;
        }

        push_missing_round(&mut points, team, number, policy, averages);
    }

    Some(points)
}

fn push_missing_round(
    points: &mut SpeakerPoints,
    team: Option<&TeamAttendance<'_>>,
    number: i32,
    policy: ScoringPolicy,
    averages: (f64, f64),
) {
    match team {
        None => {
            points.speaks.push(0.0);
            points.ranks.push(0.0);
        }
        Some(team) => {
            let no_show = team.no_shows.contains(&number);
            if team.byes.contains(&number) || (no_show && number <= policy.lenient_late_through) {
                points.speaks.push(averages.0);
                points.ranks.push(averages.1);
            } else if no_show {
                points.speaks.push(0.0);
                points.ranks.push(3.5);
            }
        }
    }
}

fn real_ballot_averages(
    groups: &[(i32, usize, usize)],
    ordered: &[Ballot<'_>],
    team: Option<TeamId>,
    current_round: i32,
) -> (f64, f64) {
    let mut speaks = 0.0;
    let mut ranks = 0.0;
    let mut count = 0;
    for &(number, start, stop) in groups {
        let entries = &ordered[start..stop];
        if number >= 1 && number < current_round && entries[0].round.forfeit(team).is_none() {
            speaks += mean(entries.iter().map(|entry| entry.speaks));
            ranks += mean(entries.iter().map(|entry| entry.ranks));
            count += 1;
        }
    }
    if count == 0 {
        (0.0, 0.0)
    } else {
        (speaks / f64::from(count), ranks / f64::from(count))
    }
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let len = values.len() as f64;
    values.fold(0.0, |sum, score| sum + score) / len
}

fn append_metric(
    output: &mut Vec<f64>,
    values: impl ExactSizeIterator<Item = f64>,
    forfeit: Option<bool>,
    debater_average: f64,
    penalty: f64,
    average_ironmen: bool,
) {
    match forfeit {
        Some(true) => output.push(debater_average),
        Some(false) => output.push(penalty),
        None if average_ironmen => output.push(mean(values)),
        None => output.extend(values),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forfeit_from_an_unrelated_debate_uses_the_actual_ballot() {
        let round = Round {
            id: 1,
            number: 1,
            government: 1,
            opposition: 2,
            outcome: Outcome::GovernmentByForfeit,
        };
        let attendance = TeamAttendance {
            id: 3,
            byes: &[],
            no_shows: &[],
        };
        let points = speaker_points(
            &[Ballot {
                round: &round,
                speaks: 27.0,
                ranks: 2.0,
            }],
            Some(&attendance),
            ScoringPolicy {
                current_round: 2,
                lenient_late_through: 0,
            },
            RoundFilter::default(),
            true,
        );
        assert_eq!(
            points,
            Some(SpeakerPoints {
                speaks: vec![27.0],
                ranks: vec![2.0]
            })
        );
    }

    #[test]
    fn a_no_show_earns_averages_only_while_lateness_is_forgiven() {
        let round = Round {
            id: 1,
            number: 1,
            government: 1,
            opposition: 2,
            outcome: Outcome::Government,
        };
        let points = speaker_points(
            &[Ballot {
                round: &round,
                speaks: 26.0,
                ranks: 2.0,
            }],
            Some(&TeamAttendance {
                id: 1,
                byes: &[2],
                no_shows: &[3, 4],
            }),
            ScoringPolicy {
                current_round: 5,
                lenient_late_through: 3,
            },
            RoundFilter::default(),
            true,
        );
        assert_eq!(
            points,
            Some(SpeakerPoints {
                speaks: vec![26.0, 26.0, 26.0, 0.0],
                ranks: vec![2.0, 2.0, 2.0, 3.5],
            })
        );
    }

    #[test]
    fn a_forfeit_earns_the_winner_averages_and_the_loser_a_penalty() {
        let round = |id, outcome| Round {
            id,
            number: id as i32,
            government: 1,
            opposition: 2,
            outcome,
        };
        let played = round(1, Outcome::Government);
        let forfeited = round(2, Outcome::GovernmentByForfeit);
        let ballot = |round, speaks, ranks| Ballot {
            round,
            speaks,
            ranks,
        };
        let one_speech_each = [ballot(&played, 26.0, 2.0), ballot(&forfeited, 0.0, 0.0)];
        let one_speaks_twice = [one_speech_each[0], one_speech_each[0], one_speech_each[1]];
        for (team, speaks, ranks) in [(1, 26.0, 2.0), (2, 0.0, 3.5)] {
            for ballots in [&one_speech_each[..], &one_speaks_twice[..]] {
                let points = speaker_points(
                    ballots,
                    Some(&TeamAttendance {
                        id: team,
                        byes: &[],
                        no_shows: &[],
                    }),
                    ScoringPolicy {
                        current_round: 3,
                        lenient_late_through: 0,
                    },
                    RoundFilter::default(),
                    true,
                );
                assert_eq!(
                    points,
                    Some(SpeakerPoints {
                        speaks: vec![26.0, speaks],
                        ranks: vec![2.0, ranks],
                    })
                );
            }
        }
    }
}
