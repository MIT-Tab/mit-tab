"""Public roster history, estimates, and their privacy boundaries."""

# pylint: disable=redefined-outer-name,unused-argument

import pytest
from django.contrib.auth import get_user_model
from django.contrib.auth.models import Group
from django.core.cache import caches
from django.urls import reverse

from mittab.apps.registration.models import RegistrationConfig
from mittab.apps.tab.auth_roles import APDA_BOARD_GROUP_NAME
from mittab.apps.tab.models import (
    AuditEvent,
    Debater,
    Judge,
    Outround,
    Round,
    School,
    Scratch,
    TabSettings,
    Team,
)
from mittab.apps.tab.tournament_calculator import calculator_context, tournament_value


@pytest.fixture
def roster(db):
    config = RegistrationConfig.get_or_create_active()
    school = School.objects.create(name="Original school")
    other = School.objects.create(name="Other school")
    debater = Debater.objects.create(
        name="Original debater", novice_status=0, school=school
    )
    team = Team.objects.create(
        name="Original team", school=school, seed=0, checked_in=False
    )
    team.debaters.add(debater)
    judge = Judge.objects.create(name="Original judge", rank=4)
    judge.schools.add(school)
    TabSettings.set("teams_public", 1)
    TabSettings.set("judges_public", 1)
    TabSettings.set("debaters_public", 1)
    TabSettings.set("tot_rounds", 5)
    caches["public"].clear()
    return config, school, other, debater, team, judge


def close_registration(config):
    config.allow_new_registrations = False
    config.save()


@pytest.mark.parametrize(
    "count,value",
    [
        (0, 0),
        (1, 8),
        (15, 8),
        (16, 12),
        (23, 12),
        (24, 13),
        (28, 13),
        (53, 16),
        (64, 18),
        (72, 19),
        (80, 20),
        (117, 20),
        (200, 20),
    ],
)
def test_apda_point_thresholds(count, value):
    assert tournament_value(count) == value


@pytest.mark.parametrize(
    "count,final",
    [
        (28, [1, 5, 8, 8, 5, 1]),
        (53, [2, 9, 16, 16, 9, 1]),
        (117, [4, 19, 36, 36, 19, 3]),
        (72, [3, 10, 23, 23, 10, 3]),
    ],
)
def test_records_match_reference_screenshots(count, final):
    context = calculator_context(count, 5)
    assert [row[0]["count"] for row in context["record_rows"]] == final
    for column in zip(*context["record_rows"]):
        assert sum(cell["count"] for cell in column if cell) == count


def test_awards_match_reference():
    assert calculator_context(28, 5)["toty"] == [
        ("Winner", 13),
        ("Finals", 9),
        ("Semis", 3.75),
        ("Quarters", 0.5),
    ]
    assert calculator_context(117, 5)["toty"][-1] == ("Octos", 1.5)
    assert ("Octos", 0.75) in calculator_context(72, 5)["toty"]
    assert all(label != "Octos" for label, _ in calculator_context(64, 5)["toty"])


def test_board_public_schema_ignores_protected_state_and_cannot_mutate(client, roster):
    config, _, _, _, team, judge = roster
    close_registration(config)
    user = get_user_model().objects.create_user(
        "roster_board", is_staff=True, is_superuser=True
    )
    group, _ = Group.objects.get_or_create(name=APDA_BOARD_GROUP_NAME)
    user.groups.add(group)
    client.force_login(user)
    assert client.get(reverse("public_expected_records")).status_code == 403
    # Open board access with completed final-round outcomes.
    other_team = Team.objects.create(name="Other team", school=team.school, seed=0)
    Round.objects.create(
        round_number=5, gov_team=team, opp_team=other_team, victor=Round.GOV
    )
    urls = [
        reverse("public_teams"),
        reverse("public_judges"),
        reverse("public_expected_records"),
    ]
    responses = [client.get(url) for url in urls]
    assert all(response.status_code == 200 for response in responses)
    assert set(responses[2].context["record_rows"][0][0]) == {"record", "count"}
    judge.rank = 9
    judge.wing_only = True
    judge.save()
    Scratch.objects.create(team=team, judge=judge, scratch_type=Scratch.TEAM_SCRATCH)
    assert [response.content for response in responses] == [
        client.get(url).content for url in urls
    ]
    protected = {
        "judges": list(Judge.objects.values()),
        "scratches": list(Scratch.objects.values()),
        "audits": list(AuditEvent.objects.values()),
        "inrounds": list(Round.objects.values()),
        "outrounds": list(Outround.objects.values()),
    }
    for url in urls:
        assert client.post(url, {"rank": 0, "name": "Hacked"}).status_code == 302
    assert protected == {
        "judges": list(Judge.objects.values()),
        "scratches": list(Scratch.objects.values()),
        "audits": list(AuditEvent.objects.values()),
        "inrounds": list(Round.objects.values()),
        "outrounds": list(Outround.objects.values()),
    }
    TabSettings.set("teams_public", 0)
    assert client.get(urls[2]).status_code == 302
