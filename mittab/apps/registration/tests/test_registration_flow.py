import pytest
from django.urls import reverse

from mittab.apps.registration.models import RegistrationConfig
from mittab.apps.tab.models import Judge, School, Scratch, TabSettings, Team


@pytest.mark.django_db
def test_team_portal_updates_team_name_and_disc_scratches(client):
    TabSettings.set("judges_public", 1)
    config = RegistrationConfig.get_or_create_active()
    config.team_name_changes_allowed = True
    config.disc_scratches_open = True
    config.disc_scratch_quantity = 2
    config.save()
    school = School.objects.create(name="Portal U")
    team = Team.objects.create(
        name="Portal Team",
        school=school,
        seed=Team.UNSEEDED,
    )
    judge_one = Judge.objects.create(name="Judge One", rank=5)
    judge_two = Judge.objects.create(name="Judge Two", rank=6)
    judge_three = Judge.objects.create(name="Judge Three", rank=7)

    response = client.post(
        reverse("team_portal_search"),
        {"team_code": team.team_code.lower()},
    )

    assert response.status_code == 302
    assert response.url == reverse("team_portal", args=[team.team_code])

    response = client.post(
        reverse("team_portal", args=[team.team_code]),
        {"action": "update_name", "name": "Portal Team Renamed"},
        follow=True,
    )

    assert response.status_code == 200
    team.refresh_from_db()
    assert team.name == "Portal Team Renamed"

    response = client.post(
        reverse("team_portal", args=[team.team_code]),
        {
            "action": "update_scratches",
            "scratch_0": str(judge_one.pk),
            "scratch_1": str(judge_two.pk),
            "scratch_2": str(judge_three.pk),
        },
        follow=True,
    )

    assert response.status_code == 200
    assert set(
        Scratch.objects.filter(team=team).values_list("judge_id", flat=True)
    ) == {judge_one.pk, judge_two.pk}

    response = client.post(
        reverse("team_portal", args=[team.team_code]),
        {
            "action": "update_scratches",
            "scratch_0": str(judge_three.pk),
            "scratch_1": "",
        },
        follow=True,
    )

    assert response.status_code == 200
    assert set(
        Scratch.objects.filter(team=team).values_list("judge_id", flat=True)
    ) == {judge_three.pk}
