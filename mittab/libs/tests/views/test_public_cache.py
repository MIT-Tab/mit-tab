# pylint: disable=W0212
import random

import pytest
from django.conf import settings as django_settings
from django.contrib.auth import get_user_model
from django.contrib.auth.models import AnonymousUser
from django.core.cache import caches
from django.http import HttpResponse
from django.test import Client, RequestFactory, TestCase
from django.urls import reverse

from mittab.apps.tab.models import Judge, Room, TabSettings, Team, Round, Outround
from mittab.apps.tab.public_rankings import set_ranking_settings
from mittab.libs.cacheing import cache_logic
from mittab.libs.cacheing.public_cache import (
    cache_public_view,
    invalidate_all_public_caches,
    invalidate_inround_public_pairings_cache,
    invalidate_outround_public_pairings_cache,
    invalidate_public_rankings_cache,
)


def test_cache_miss_preserves_the_pairing_random_state(settings):
    settings.CACHES = {"default": {
        "BACKEND": "django.core.cache.backends.locmem.LocMemCache",
        "LOCATION": "cache-miss-preserves-pairing-random-state",
    }}

    @cache_logic.cache(seconds=20, stampede=20)
    def result():
        return "cached"

    state = random.getstate()
    assert result() == "cached"
    assert random.getstate() == state


def test_rankings_invalidation_discards_a_calculation_completed_after_commit(settings):
    settings.CACHES = {
        **settings.CACHES,
        **{
            alias: {"BACKEND": "django.core.cache.backends.locmem.LocMemCache",
                    "LOCATION": f"tabulation-cache-version-test-{alias}"}
            for alias in ("default", "public")
        },
    }
    scores = [27, 28]

    @cache_logic.cache(tabulation=True)
    def total():
        old_score = scores.pop(0)
        if scores:
            cache_logic.invalidate_tabulation_cache()
        return old_score

    def rankings():
        return total()

    assert cache_logic.cache_tabulation_result(rankings, "test_rankings") == 27
    assert cache_logic.cache_tabulation_result(rankings, "test_rankings") == 28
    assert cache_logic.cache_tabulation_result(rankings, "test_rankings") == 28

    # A pairing calculation can read its tentative data without publishing it.
    scores.append(99)
    with cache_logic.tabulation_cache_scope(isolated=True):
        assert cache_logic.cache_tabulation_result(rankings, "test_rankings") == 99
    assert cache_logic.cache_tabulation_result(rankings, "test_rankings") == 28


def test_outround_invalidation_discards_in_flight_render_for_that_division(settings):
    settings.CACHES = {**settings.CACHES, "public": {
        "BACKEND": "django.core.cache.backends.locmem.LocMemCache",
        "LOCATION": "outround-invalidation-discards-in-flight-render",
    }}
    request = RequestFactory().get("/public/outrounds/0/")
    request.user = AnonymousUser()
    renders = {0: 0, 1: 0}

    @cache_public_view()
    def outround_pretty_pair(_request, type_of_round):
        renders[type_of_round] += 1
        if type_of_round == 0 and renders[0] == 1:
            # Complete an old render after publishing the new bracket.
            invalidate_outround_public_pairings_cache(0)
        return HttpResponse(str(renders[type_of_round]))

    assert outround_pretty_pair(request, type_of_round=1).content == b"1"
    assert outround_pretty_pair(request, type_of_round=0).content == b"1"
    assert outround_pretty_pair(request, type_of_round=0).content == b"2"
    assert outround_pretty_pair(request, type_of_round=1).content == b"1"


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

    def test_starting_outrounds_updates_cached_homepage_links(self):
        outround = Outround.objects.filter(type_of_round=Outround.VARSITY).first()
        Outround.objects.all().delete()
        response = self.client.get(reverse("public_home"))
        self.assertContains(response, '<span class="title">Released Pairings</span>')

        outround.pk = None
        outround.save()
        invalidate_outround_public_pairings_cache(Outround.VARSITY)
        response = self.client.get(reverse("public_home"))
        self.assertNotContains(response, '<span class="title">Released Pairings</span>')
        self.assertContains(response, '<span class="title">Varsity Outrounds</span>')
        self.assertContains(response, f'href="{reverse("pretty_pair")}"')

    def test_publication_changes_update_cached_homepage_links(self):
        Outround.objects.all().delete()
        response = self.client.get(reverse("public_home"))
        self.assertContains(response, '<span class="title">Public Team Results</span>')

        set_ranking_settings("team", False, include_speaks=True, max_visible=1000)
        invalidate_public_rankings_cache()
        response = self.client.get(reverse("public_home"))
        self.assertNotContains(
            response, '<span class="title">Public Team Results</span>'
        )
        self.assertNotContains(response, f'href="{reverse("rank_teams_public")}"')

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

    def test_cache_invalidation_and_separation(self):
        """Test cache invalidation on setting changes and auth state separation."""

        # Test pairing release toggle invalidates cache
        pairing_views = [
            reverse("pretty_pair"),
            reverse("missing_ballots"),
            reverse("public_home"),
        ]

        for url in pairing_views:
            self.client.get(url)

        # Verify cache is populated
        initial_count = self._get_cache_key_count()
        if initial_count >= 0:
            self.assertGreater(initial_count, 0, "Cache should be populated")

        # Get initial content when pairing is released
        response_released = self.client.get(reverse("pretty_pair"))
        self.assertEqual(response_released.status_code, 200)
        content_released = response_released.content.decode()

        # Toggle pairing release (simulate unpublishing)
        TabSettings.set("pairing_released", 0)
        invalidate_inround_public_pairings_cache()

        response_unreleased = self.client.get(reverse("pretty_pair"))
        self.assertEqual(response_unreleased.status_code, 200)
        content_unreleased = response_unreleased.content.decode()

        # Content should be different (teams hidden when unpublished)
        self.assertNotEqual(content_released, content_unreleased,
            "Content should change when pairing release status changes")

        # Toggle back and verify content matches
        TabSettings.set("pairing_released", 1)
        invalidate_inround_public_pairings_cache()
        response_rereleased = self.client.get(reverse("pretty_pair"))
        content_rereleased = response_rereleased.content.decode()
        self.assertEqual(content_released, content_rereleased,
            "Content should match when pairing is re-released")

        # Test that invalidate_all_public_caches works
        all_views = [
            reverse("public_judges"),
            reverse("public_teams"),
            reverse("rank_teams_public"),
            reverse("pretty_pair"),
            reverse("public_home"),
        ]

        for url in all_views:
            response = self.client.get(url)
            self.assertEqual(response.status_code, 200)

        populated_count = self._get_cache_key_count()
        if populated_count >= 0:
            self.assertGreater(populated_count, 0, "Cache should be populated")

        # Simulate what invalidate_all_public_caches does
        self.cache.clear()
        cleared_count = self._get_cache_key_count()
        if cleared_count >= 0:
            self.assertEqual(cleared_count, 0, "Cache should be cleared")

        # Verify fresh content is generated
        for url in all_views:
            response = self.client.get(url)
            self.assertEqual(response.status_code, 200,
                f"Should be able to regenerate content for {url}")

    def test_invalidation_clears_historical_pairing_variants(self):
        """Pairing changes must invalidate cached round-specific pages."""
        history_url = reverse("previous_pretty_pair", args=[1])

        response = self.client.get(history_url)
        self.assertEqual(response.status_code, 200)

        TabSettings.set("cur_round", 2)
        invalidate_all_public_caches()

        self.assertEqual(self.client.get(history_url).status_code, 404)

    def test_public_pairings_with_session_or_query_are_private(self):
        url = reverse("pretty_pair")
        anon = Client()
        self.assertIn("s-maxage=10", anon.get(url)["Cache-Control"])

        visitor_with_session = Client()
        visitor_with_session.cookies[django_settings.SESSION_COOKIE_NAME] = (
            "expired-session"
        )
        staff = Client()
        staff_user = get_user_model().objects.create_user(username="pairings-staff")
        staff.force_login(staff_user)
        for response in (
            visitor_with_session.get(url),
            staff.get(url),
            anon.get(url, {"preview": "1"}),
        ):
            self.assertEqual(response.status_code, 200)
            self.assertIn("no-store", response["Cache-Control"])
            self.assertNotIn("s-maxage", response["Cache-Control"])

        self.assertIn("s-maxage=10", Client().get(url)["Cache-Control"])

    def test_login_and_code_routes_never_cache_pages_or_redirects(self):
        team = Team.objects.first()
        team.set_unique_team_code()
        Team.objects.filter(pk=team.pk).update(team_code=team.team_code)
        judge = Judge.objects.first()
        judge.set_unique_ballot_code()
        judge.save()
        for url in (
            reverse("tab_login"),
            reverse("team_portal_search"),
            reverse("team_portal", args=[team.team_code]),
            reverse("e_ballot_search"),
            reverse("judge_portal", args=[judge.ballot_code]),
            reverse("enter_e_ballot", args=[judge.ballot_code]),
            reverse("previous_ballots", args=[judge.ballot_code]),
            reverse("view_submitted_ballot", args=[judge.ballot_code]),
            reverse("team_portal", args=["invalid-code"]),
            reverse("judge_portal", args=["invalid-code"]),
        ):
            with self.subTest(url=url):
                response = Client().get(url)
                self.assertIn("no-store", response["Cache-Control"])
                self.assertNotIn("s-maxage", response["Cache-Control"])

        for name, data in (
            ("team_portal_search", {"team_code": team.team_code}),
            ("e_ballot_search", {"ballot_code": judge.ballot_code}),
        ):
            response = Client().post(reverse(name), data)
            self.assertEqual(response.status_code, 302)
            self.assertIn("no-store", response["Cache-Control"])

    def test_inflight_render_cannot_restore_a_withdrawn_pairing(self):
        released = True

        @cache_public_view()
        def pretty_pair(_request):
            nonlocal released
            if released:
                # Simulate another worker withdrawing the pairing during render.
                released = False
                invalidate_inround_public_pairings_cache()
                return HttpResponse("previous pairing")
            return HttpResponse("pairing in progress")

        request = Client().get(reverse("public_home")).wsgi_request
        self.assertEqual(pretty_pair(request).content, b"previous pairing")
        self.assertEqual(pretty_pair(request).content, b"pairing in progress")

    def test_permission_and_visibility_changes(self):
        """Test that changing permissions and 
            visibility settings affects content and cache."""

        team = Team.objects.first()
        judge = Round.objects.filter(round_number=1).first().chair
        v_out = Outround.objects.filter(type_of_round=Outround.VARSITY).first()
        n_out = Outround.objects.filter(type_of_round=Outround.NOVICE).first()

        # Test public permission toggles with config
        permission_tests = [
            {
                'setting': 'teams_public',
                'url': reverse("public_teams"),
                'visible_content': team.name,
                'enabled': 1,
                'disabled': 0,
            },
            {
                'setting': 'judges_public',
                'url': reverse("public_judges"),
                'visible_content': judge.name,
                'enabled': 1,
                'disabled': 0,
            },
            {
                'setting': 'team_ranking_visibility',
                'url': reverse("rank_teams_public"),
                'visible_content': team.name,
                'enabled': True,
                'disabled': False,
                'toggle': lambda value: set_ranking_settings("team", value, True, 1000),
            },
        ]

        for test in permission_tests:
            # Test enabled state
            self.cache.clear()
            enabled_value = test.get('enabled', 1)
            disabled_value = test.get('disabled', 0)
            toggle = test.get('toggle')
            if toggle:
                toggle(bool(enabled_value))
            else:
                TabSettings.set(test['setting'], enabled_value)
            response = self.client.get(test['url'])
            self.assertEqual(response.status_code, 200)
            self.assertIn(test['visible_content'], response.content.decode(),
                f"Content should be visible when {test['setting']}={enabled_value}")

            # Test disabled state (should redirect)
            self.cache.clear()
            if toggle:
                toggle(bool(disabled_value))
            else:
                TabSettings.set(test['setting'], disabled_value)
            response = self.client.get(test['url'])
            self.assertEqual(response.status_code, 302,
                f"Should redirect when {test['setting']}={disabled_value}")

        # Test outround visibility settings
        outround_tests = [
            {
                'setting': 'var_teams_visible',
                'url': reverse("outround_pretty_pair", args=[0]),
                'outround': v_out,
                'visible_value': 2,
                'hidden_value': 256,
            },
            {
                'setting': 'nov_teams_visible',
                'url': reverse("outround_pretty_pair", args=[1]),
                'outround': n_out,
                'visible_value': 2,
                'hidden_value': 256,
            },
        ]

        for test in outround_tests:
            # Test visible state
            self.cache.clear()
            TabSettings.set(test['setting'], test['visible_value'])
            response = self.client.get(test['url'])
            self.assertEqual(response.status_code, 200)
            self.assertIn(test['outround'].gov_team.name,
                          response.content.decode(),
                f"Outround should be visible when "
                f"{test['setting']}={test['visible_value']}")

            # Test hidden state
            self.cache.clear()
            TabSettings.set(test['setting'], test['hidden_value'])
            response = self.client.get(test['url'])
            self.assertEqual(response.status_code, 302)

    def test_authenticated_cache_separation(self):
        """Authenticated requests leave the anonymous cache untouched."""

        url = reverse("public_teams")
        TabSettings.set("teams_public", 1)

        # Request as unauthenticated
        self.cache.clear()
        unauth_resp = self.client.get(url)
        self.assertEqual(unauth_resp.status_code, 200)
        after_unauth = self._get_cache_key_count()

        staff = Client()
        self.assertTrue(staff.login(username='tab', password='password'))
        auth_resp = staff.get(url)
        self.assertIn(auth_resp.status_code, [200, 302])
        self.assertIn("no-store", auth_resp["Cache-Control"])
        after_auth = self._get_cache_key_count()

        if after_unauth >= 0 and after_auth >= 0:
            self.assertEqual(after_auth, after_unauth)

        # Logout and verify unauthenticated behavior is consistent
        second_unauth = self.client.get(url)
        self.assertEqual(second_unauth.status_code, 200,
            "Unauthenticated users should get consistent responses")
