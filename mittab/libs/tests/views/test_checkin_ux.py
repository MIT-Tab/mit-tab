import pytest
from django.contrib.auth import get_user_model
from django.contrib.auth.models import Group
from django.test import Client, TestCase
from django.urls import reverse

from mittab.apps.tab.auth_roles import APDA_BOARD_GROUP_NAME
from mittab.apps.tab.models import TabSettings, Team


@pytest.mark.django_db(transaction=True)
class TestCheckinUx(TestCase):
    fixtures = ["testing_finished_db"]

    def setUp(self):
        super().setUp()
        self.client = Client()
        self.user = get_user_model().objects.create_superuser(
            username="checkin-ux-user",
            password="testpass123",
            email="checkin-ux@example.com",
        )
        self.client.force_login(self.user)
        TabSettings.set("cur_round", 2)

    def test_team_bulk_undo_is_unavailable_to_board(self):
        teams = list(Team.objects.order_by("pk")[:2])
        Team.objects.filter(pk=teams[0].pk).update(checked_in=True)
        Team.objects.filter(pk=teams[1].pk).update(checked_in=False)
        endpoint = reverse("bulk_check_in")
        change = self.client.post(endpoint, {
            "entity_type": "team",
            "entity_ids[]": [team.pk for team in teams],
            "action": "check_out",
            "include_undo": True,
        }).json()["undo"]

        board = get_user_model().objects.create_user(username="checkin-board")
        group, _ = Group.objects.get_or_create(name=APDA_BOARD_GROUP_NAME)
        board.groups.add(group)
        board_client = Client()
        board_client.force_login(board)
        undo = {"entity_type": "team", "action": "undo", "change_id": change["id"]}
        self.assertIn(board_client.post(endpoint, undo).status_code, {302, 403})
        teams[0].refresh_from_db()
        self.assertFalse(teams[0].checked_in)

        self.assertEqual(self.client.post(endpoint, undo).status_code, 200)
        for team in teams:
            team.refresh_from_db()
        self.assertEqual([team.checked_in for team in teams], [True, False])
