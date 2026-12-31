"""'Bubble Rounds' judge priority flags debates where exactly one team has one loss."""
from types import SimpleNamespace
from unittest.mock import patch

import pytest

from mittab.libs import assign_judges


def is_bubble(round_number, gov_wins, opp_wins):
    pairing = SimpleNamespace(gov_team="gov", opp_team="opp")
    wins = {"gov": gov_wins, "opp": opp_wins}
    with patch.object(
        assign_judges.tab_logic.stats, "tot_wins", side_effect=wins.__getitem__
    ):
        return assign_judges.is_bubble_round(pairing, round_number)


@pytest.mark.parametrize(
    "round_number,gov_wins,opp_wins,expected",
    [
        (5, 3, 2, True),
        (5, 4, 3, True),
        (5, 4, 4, False),
        (5, 3, 3, False),
        (5, 2, 1, False),
        (2, 0, 1, True),
        (2, 1, 1, False),
        (2, 0, 0, False),
    ],
)
def test_bubble_round_predicate(round_number, gov_wins, opp_wins, expected):
    assert is_bubble(round_number, gov_wins, opp_wins) is expected
