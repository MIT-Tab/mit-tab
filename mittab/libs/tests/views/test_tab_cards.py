"""Publication, bulk rendering, and cache isolation for tab cards."""
from unittest.mock import patch

from django.core.cache import caches
from django.test import TestCase
from django.urls import reverse

from mittab.apps.tab.models import Outround, TabSettings, Team
from mittab.apps.tab.tab_cards import get_tab_cards
from mittab.libs.cacheing import cache_logic
from mittab.libs.cacheing.public_cache import invalidate_all_public_caches


class TestTabCards(TestCase):
    fixtures = ["testing_finished_db"]

    def setUp(self):
        caches["public"].clear()
        cache_logic.clear_cache()
        Outround.objects.all().delete()
        self.team = Team.objects.first()
        self.outround = Outround.objects.create(
            gov_team=self.team,
            opp_team=Team.objects.last(),
            num_teams=8,
            type_of_round=Outround.VARSITY,
        )
        TabSettings.set("var_teams_visible", 256)
        TabSettings.set("nov_teams_visible", 256)
        TabSettings.objects.filter(key="publish_tab_cards_with_first_outround").delete()
        self.public_url = reverse("public_tab_cards")

    def tearDown(self):
        caches["public"].clear()
        cache_logic.clear_cache()
        super().tearDown()

    def release(self, division=Outround.VARSITY):
        key = ("var_teams_visible" if division == Outround.VARSITY
               else "nov_teams_visible")
        TabSettings.set(key, 8)

    def test_public_cards_are_cached_and_invalidated(self):
        self.release()
        with patch("mittab.apps.tab.views.tab_card_views.get_tab_cards",
                   wraps=get_tab_cards) as builder:
            first = self.client.get(self.public_url)
            second = self.client.get(self.public_url)
            self.assertEqual(first.content, second.content)
            self.assertEqual(builder.call_count, 1)
            self.assertIn("public", first["Cache-Control"])
            self.assertIn("s-maxage=10", first["Cache-Control"])
            self.assertNotIn("sessionid", first.cookies)
            invalidate_all_public_caches()
            self.client.get(self.public_url)
            self.assertEqual(builder.call_count, 2)
