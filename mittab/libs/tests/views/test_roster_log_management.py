"""Publication timing, import exclusion, and editable public-only history."""

# pylint: disable=redefined-outer-name,unused-argument

import pytest
from django.contrib.auth import get_user_model
from django.contrib.auth.models import Group
from django.urls import reverse

from mittab.apps.registration.models import RegistrationConfig
from mittab.apps.tab.auth_roles import APDA_BOARD_GROUP_NAME
from mittab.apps.tab.models import (
    AuditEvent,
    Judge,
    PublicRosterChange,
    Round,
    School,
    TabSettings,
    Team,
)

pytestmark = pytest.mark.django_db


@pytest.fixture
def unpublished_roster(db):
    config = RegistrationConfig.get_or_create_active()
    config.allow_new_registrations = True
    config.save()
    TabSettings.set("teams_public", 0)
    TabSettings.set("judges_public", 1)
    TabSettings.set("start_tournament_wizard_completed", 1)
    judge = Judge.objects.create(name="Initial judge", rank=4)
    return config, judge


@pytest.fixture
def editable_entry(unpublished_roster):
    config, judge = unpublished_roster
    config.allow_new_registrations = False
    config.save()
    TabSettings.set("teams_public", 1)
    entry = PublicRosterChange.objects.create(
        list_kind="teams", message="Original entry"
    )
    admin = get_user_model().objects.create_superuser("log_admin", password="password")
    AuditEvent.record(judge, AuditEvent.EDIT, admin, changes={"private": "untouched"})
    return entry, admin


@pytest.mark.parametrize("role", ["anonymous", "staff", "board"])
def test_non_admins_and_board_superusers_cannot_manage_history(
    client, editable_entry, role
):
    entry, admin = editable_entry
    if role == "staff":
        user = get_user_model().objects.create_user("limited_staff", is_staff=True)
        client.force_login(user)
    elif role == "board":
        group, _ = Group.objects.get_or_create(name=APDA_BOARD_GROUP_NAME)
        admin.groups.add(group)
        client.force_login(admin)
        # Open board access, preserving the board restriction over superuser power.
        school = School.objects.create(name="Board school")
        first = Team.objects.create(name="Board one", school=school, seed=0)
        second = Team.objects.create(name="Board two", school=school, seed=0)
        TabSettings.set("tot_rounds", 5)
        Round.objects.create(
            round_number=5, gov_team=first, opp_team=second, victor=Round.GOV
        )
    before = list(PublicRosterChange.objects.values())
    audits = list(AuditEvent.objects.values())
    for url in (
        reverse("manage_roster_log"),
        reverse("edit_roster_log", args=[entry.pk]),
    ):
        assert client.get(url).status_code == 302
        assert client.post(url, {"action": "delete"}).status_code == (
            200 if role == "anonymous" else 302
        )
    assert list(PublicRosterChange.objects.values()) == before
    assert list(AuditEvent.objects.values()) == audits
