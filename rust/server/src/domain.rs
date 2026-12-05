//! Core tournament domain value types shared across handlers and storage.

use mittab_tabulation::ballots::Outcome;

/// Canonical `tab_tabsettings.key` identifiers.
pub mod setting_key {
    pub const CUR_ROUND: &str = "cur_round";
    pub const TOT_ROUNDS: &str = "tot_rounds";
    pub const PAIRING_RELEASED: &str = "pairing_released";
}

/// Tournament division (`type_of_round` / `type_of_team` in MySQL).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
#[allow(dead_code)]
pub enum Division {
    Varsity = 0,
    Novice = 1,
}

#[allow(dead_code)]
impl Division {
    pub const fn from_db(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Varsity),
            1 => Some(Self::Novice),
            _ => None,
        }
    }

    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Varsity => "Varsity",
            Self::Novice => "Novice",
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Varsity => "varsity",
            Self::Novice => "novice",
        }
    }
}

/// Debate decision stored in `tab_round.victor` and `tab_outround.victor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum Victor {
    Undecided = 0,
    Gov = 1,
    Opp = 2,
    GovForfeit = 3,
    OppForfeit = 4,
    AllDrop = 5,
    AllWin = 6,
}

impl Victor {
    pub const fn from_db(raw: i32) -> Self {
        match raw {
            1 => Self::Gov,
            2 => Self::Opp,
            3 => Self::GovForfeit,
            4 => Self::OppForfeit,
            5 => Self::AllDrop,
            6 => Self::AllWin,
            _ => Self::Undecided,
        }
    }

    pub const fn to_outcome(self) -> Outcome {
        match self {
            Self::Undecided => Outcome::Pending,
            Self::Gov => Outcome::Government,
            Self::Opp => Outcome::Opposition,
            Self::GovForfeit => Outcome::GovernmentByForfeit,
            Self::OppForfeit => Outcome::OppositionByForfeit,
            Self::AllDrop => Outcome::BothLose,
            Self::AllWin => Outcome::BothWin,
        }
    }

    pub const fn gov_won(self) -> bool {
        matches!(self, Self::Gov | Self::GovForfeit)
    }

    pub const fn opp_won(self) -> bool {
        matches!(self, Self::Opp | Self::OppForfeit)
    }

    pub const fn gov_forfeit_win(self) -> bool {
        matches!(self, Self::GovForfeit | Self::AllWin)
    }

    pub const fn opp_forfeit_win(self) -> bool {
        matches!(self, Self::OppForfeit | Self::AllWin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn victor_maps_all_database_codes_to_tabulation_outcomes() {
        assert_eq!(Victor::from_db(0).to_outcome(), Outcome::Pending);
        assert_eq!(Victor::from_db(1).to_outcome(), Outcome::Government);
        assert_eq!(Victor::from_db(2).to_outcome(), Outcome::Opposition);
        assert_eq!(
            Victor::from_db(3).to_outcome(),
            Outcome::GovernmentByForfeit
        );
        assert_eq!(
            Victor::from_db(4).to_outcome(),
            Outcome::OppositionByForfeit
        );
        assert_eq!(Victor::from_db(5).to_outcome(), Outcome::BothLose);
        assert_eq!(Victor::from_db(6).to_outcome(), Outcome::BothWin);
        assert_eq!(Victor::from_db(99).to_outcome(), Outcome::Pending);
        assert!(Victor::from_db(1).gov_won());
        assert!(Victor::from_db(3).gov_won());
        assert!(Victor::from_db(2).opp_won());
        assert!(Victor::from_db(4).opp_won());
        assert!(!Victor::from_db(0).gov_won());
        assert!(!Victor::from_db(0).opp_won());
        assert!(Victor::from_db(3).gov_forfeit_win());
        assert!(Victor::from_db(6).gov_forfeit_win());
        assert!(Victor::from_db(4).opp_forfeit_win());
        assert!(Victor::from_db(6).opp_forfeit_win());
    }

    #[test]
    fn division_maps_varsity_and_novice() {
        assert_eq!(Division::from_db(0), Some(Division::Varsity));
        assert_eq!(Division::from_db(1), Some(Division::Novice));
        assert_eq!(Division::from_db(2), None);
        assert_eq!(Division::Varsity.as_i32(), 0);
        assert_eq!(Division::Novice.as_i32(), 1);
        assert_eq!(Division::Varsity.label(), "Varsity");
        assert_eq!(Division::Novice.slug(), "novice");
    }
}
