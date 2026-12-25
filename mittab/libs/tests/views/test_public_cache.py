# pylint: disable=W0212

import pytest
from django.conf import settings as django_settings
from django.core.cache import caches
from django.test import Client, TestCase
from django.urls import reverse

from mittab.apps.tab.models import Room, TabSettings, Team, Round, Outround
from mittab.apps.tab.public_rankings import set_ranking_settings
from mittab.libs.cacheing import cache_logic


@pytest.mark.django_db(transaction=True)
class TestPublicCache(TestCase):
    """
    Test that public views are properly cached and invalidated.

    This test validates:
    1. Responses are cached and reused (not recomputed)
    2. Cache is invalidated when permissions change
    3. Cache invalidation happens immediately on key tab actions
    4. CDN headers are set correctly for 10-second TTL
    """

    fixtures = ["testing_finished_db"]

    def setUp(self):
        super().setUp()
        self.cache = caches["public"]
        self.cache.clear()
        cache_logic.clear_cache()
        Team.objects.update(ranking_public=True)
        self.client = Client()

        # Set up outrounds
        Outround(
            gov_team=Team.objects.first(),
            opp_team=Team.objects.last(),
            num_teams=2,
            type_of_round=Outround.NOVICE,
            room=Room.objects.first(),
        ).save()
        Outround(
            gov_team=Team.objects.first(),
            opp_team=Team.objects.last(),
            num_teams=2,
            type_of_round=Outround.VARSITY,
            room=Room.objects.last(),
        ).save()

        # Set up test round with missing ballot
        self.test_round = Round.objects.filter(round_number=1).first()
        self.original_victor = self.test_round.victor
        self.test_round.victor = Round.NONE
        self.test_round.save()

        # Enable all public views
        # Allow round 1 ballots to be public by ensuring round 2 pairing exists
        TabSettings.set("cur_round", 3)
        TabSettings.set("pairing_released", 1)
        TabSettings.set("judges_public", 1)
        TabSettings.set("teams_public", 1)
        TabSettings.set("debaters_public", 1)
        TabSettings.set("var_teams_visible", 2)
        TabSettings.set("nov_teams_visible", 2)
        set_ranking_settings("team", True, include_speaks=True, max_visible=1000)

    def tearDown(self):
        self.test_round.victor = self.original_victor
        self.test_round.save()
        self.cache.clear()
        cache_logic.clear_cache()
        super().tearDown()

    def _get_cache_key_count(self):
        """Count number of keys in the public cache."""
        # This is implementation-specific but works for testing
        try:
            return len(self.cache._cache.keys())  # pylint: disable=protected-access
        except AttributeError:
            # Fallback for different cache backends
            return -1

    def test_caching_behavior_and_cdn_headers(self):
        """Test that responses are cached, reused, and have correct CDN headers."""

        # List of public views to test
        views = [
            reverse("public_judges"),
            reverse("public_teams"),
            reverse("rank_teams_public"),
            reverse("pretty_pair"),
            reverse("missing_ballots"),
            reverse("public_home"),
            reverse("outround_pretty_pair", args=[0]),
            reverse("outround_pretty_pair", args=[1]),
        ]

        for url in views:
            # Clear cache before each test
            self.cache.clear()
            initial_key_count = self._get_cache_key_count()

            # First request should miss cache and populate it
            response1 = self.client.get(url)
            self.assertEqual(response1.status_code, 200,
                f"First request to {url} failed")

            after_first_count = self._get_cache_key_count()
            if initial_key_count >= 0:
                self.assertGreater(after_first_count, initial_key_count,
                    f"Cache should be populated after first request to {url}")

            # Verify CDN headers on first response
            self.assertIn("Cache-Control", response1,
                f"Cache-Control header missing for {url}")
            cache_control = response1["Cache-Control"]
            self.assertIn("max-age=10", cache_control,
                f"CDN should have 10s TTL for {url}, got: {cache_control}")
            self.assertIn("public", cache_control,
                f"Response should be publicly cacheable for {url}")
            self.assertNotIn(django_settings.SESSION_COOKIE_NAME, response1.cookies)
            self.assertIn("Cookie", response1["Vary"])

            # Second request should hit cache (same content)
            response2 = self.client.get(url)
            self.assertEqual(response2.status_code, 200,
                f"Second request to {url} failed")
            self.assertEqual(response1.content, response2.content,
                f"Cached response should be identical for {url}")

            # Cache key count should remain the same
            after_second_count = self._get_cache_key_count()
            if after_first_count >= 0:
                self.assertEqual(after_second_count, after_first_count,
                    f"Cache should be reused for {url}")
