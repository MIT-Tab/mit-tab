from unittest.mock import patch

import pytest
from django.contrib.auth import get_user_model
from django.contrib.auth.models import Group
from django.test import Client, TestCase
from django.urls import reverse

from mittab.apps.tab.auth_roles import APDA_BOARD_GROUP_NAME


@pytest.mark.django_db(transaction=True)
class TestTournamentTodo(TestCase):
    def setUp(self):
        super().setUp()
        self.client = Client()
        self.user = get_user_model().objects.create_superuser(
            username="todo_user",
            password="todo_pass_123",
            email="todo@test.com",
        )

    def test_board_login_redirects_to_board_home(self):
        group = Group.objects.create(name=APDA_BOARD_GROUP_NAME)
        self.user.is_superuser = False
        self.user.save(update_fields=["is_superuser"])
        self.user.groups.add(group)

        with patch(
            "mittab.apps.tab.auth_backends.is_apda_board_access_open",
            return_value=True,
        ):
            response = self.client.post(
                reverse("tab_login"),
                {"username": "todo_user", "password": "todo_pass_123"},
            )

        self.assertEqual(response.status_code, 302)
        self.assertEqual(response["Location"], reverse("apda_board_home"))

    def test_board_login_skips_explicit_todo_redirect(self):
        group = Group.objects.create(name=APDA_BOARD_GROUP_NAME)
        self.user.is_superuser = False
        self.user.save(update_fields=["is_superuser"])
        self.user.groups.add(group)

        with patch(
            "mittab.apps.tab.auth_backends.is_apda_board_access_open",
            return_value=True,
        ):
            response = self.client.post(
                f'{reverse("tab_login")}?next={reverse("tournament_todo")}',
                {"username": "todo_user", "password": "todo_pass_123"},
            )

        self.assertEqual(response.status_code, 302)
        self.assertEqual(response["Location"], reverse("apda_board_home"))

    def test_todo_description_is_escaped_in_template(self):
        self.client.login(username="todo_user", password="todo_pass_123")
        injected_description = "<script>alert('xss')</script>"
        mocked_steps = [
            {
                "slug": "unsafe_desc",
                "title": "Unsafe Description",
                "description": injected_description,
                "url": "",
                "checked": False,
                "auto_completed": False,
                "phase": "before_tournament",
            },
        ]

        with patch(
            "mittab.apps.tab.views.tournament_todo_views.get_tournament_todo_steps",
            return_value=mocked_steps,
        ):
            response = self.client.get(reverse("tournament_todo"))

        self.assertEqual(response.status_code, 200)
        content = response.content.decode("utf-8")
        self.assertIn("&lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;", content)
        self.assertNotIn(injected_description, content)
        self.assertNotIn('data-html="true"', content)
