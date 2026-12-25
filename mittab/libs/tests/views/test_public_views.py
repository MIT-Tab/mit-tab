# pylint: disable=too-many-lines

import pytest
from django.core.cache import caches
from django.test import TestCase
from nplusone.core import profiler

from mittab.apps.tab.models import Outround, Room, Round, TabSettings, Team
from mittab.apps.tab.public_rankings import (
    set_ballot_round_settings,
    set_ranking_settings,
)
from mittab.apps.tab.public_pages import (
    get_active_public_page_flags,
    get_public_page_availability,
)
from mittab.libs.cacheing import cache_logic


@pytest.mark.django_db(transaction=True)
class TestPublicViews(TestCase):
    fixtures = ["testing_finished_db"]

    def setUp(self):
        super().setUp()
        caches["public"].clear()
        cache_logic.clear_cache()

        # Ensure ballots are eligible for public display regardless of fixture defaults
        Team.objects.update(ranking_public=True)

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

        # Pairing for the next round (3) has started, so round 2 ballots may show
        TabSettings.set("cur_round", 3)
        TabSettings.set("tot_rounds", 5)

        # Mark the most recent round (cur_round - 1) as missing a ballot
        self.test_round = Round.objects.filter(
            round_number=TabSettings.get("cur_round") - 1
        ).first()
        self.original_victor = self.test_round.victor
        self.test_round.victor = Round.NONE
        self.test_round.save()
        TabSettings.set("pairing_released", 1)
        TabSettings.set("judges_public", 1)
        TabSettings.set("teams_public", 1)
        TabSettings.set("debaters_public", 1)
        TabSettings.set("var_teams_visible", 2)  # Show finals and above
        TabSettings.set("nov_teams_visible", 2)  # Show finals and above

        set_ranking_settings("team", True, include_speaks=True, max_visible=1000)
        set_ranking_settings("varsity", True, include_speaks=True, max_visible=10)
        set_ranking_settings("novice", True, include_speaks=True, max_visible=10)
        set_ballot_round_settings(1, True, include_speaks=False, include_ranks=False)

    def tearDown(self):
        # Restore the original victor value to avoid polluting other tests
        self.test_round.victor = self.original_victor
        self.test_round.save()
        caches["public"].clear()
        cache_logic.clear_cache()
        super().tearDown()

    def test_public_link_rules_use_bounded_queries(self):
        # Warm settings/display caches, then ensure round rows are queried in bulk.
        get_public_page_availability()
        with self.assertNumQueries(4), profiler.Profiler():
            get_active_public_page_flags()
