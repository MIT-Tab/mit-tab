"""Query budgets for the cold paths reported by production N+1 monitoring."""

from django.core.cache import caches
from django.test import TestCase
from django.urls import reverse

from mittab.apps.tab.models import (
    AuditEvent,
    BreakingTeam,
    Debater,
    Judge,
    Outround,
    Room,
    Round,
    RoundStats,
    School,
    TabSettings,
    Team,
)
from mittab.libs.cacheing.public_cache import PUBLIC_CACHE_ALIAS


class TestQueryLoading(TestCase):
    def setUp(self):
        caches["default"].clear()
        caches["filesystem"].clear()
        caches[PUBLIC_CACHE_ALIAS].clear()
        self.school = School.objects.create(name="School", apda_id=123)
        self.member_school = School.objects.create(name="Member school", apda_id=456)
        self.judge = Judge.objects.create(name="Judge", rank=1)
        self.room = Room.objects.create(name="Room", rank=1)
        self.teams = []
        for seed in range(1, 9):
            team = Team.objects.create(name=f"Team {seed}", school=self.school, seed=0)
            for member in range(2):
                debater = Debater.objects.create(
                    name=f"Speaker {seed}-{member}", novice_status=member,
                    school=self.member_school if member else None,
                )
                team.debaters.add(debater)
            BreakingTeam.objects.create(team=team, seed=seed, effective_seed=seed)
            self.teams.append(team)
        for index in range(4):
            pairing = Round.objects.create(
                gov_team=self.teams[index], opp_team=self.teams[7 - index],
                round_number=1, room=self.room, chair=self.judge, victor=Round.GOV,
            )
            pairing.judges.add(self.judge)
            RoundStats.objects.create(
                round=pairing, debater=pairing.gov_team.debaters.first(),
                debater_role="pm", speaks=27, ranks=1,
            )
            AuditEvent.record(pairing, AuditEvent.MANUAL_JUDGE_ASSIGN,
                              changes={"assigned_judge": self.judge.name})
        TabSettings.set("tot_rounds", 1)
        TabSettings.set("cur_round", 2)
        TabSettings.set("var_teams_visible", 8)
        TabSettings.set("debaters_public", 1)

    def _outround(self, index=0, **kwargs):
        pairing = Outround.objects.create(
            gov_team=self.teams[index], opp_team=self.teams[7 - index],
            room=self.room, chair=self.judge, num_teams=8, **kwargs,
        )
        pairing.judges.add(self.judge)
        return pairing

    def test_advancing_teams_exclude_eliminated_and_currently_paired_teams(self):
        self._outround(victor=Outround.GOV)
        Outround.objects.create(
            gov_team=self.teams[1], opp_team=self.teams[2], num_teams=4,
            victor=Outround.OPP_VIA_FORFEIT,
        )
        response = self.client.get(reverse("outround_pretty_pair", args=[0]))
        excluded = response.context["outround_pairings"][0]["excluded"]
        self.assertEqual([team.pk for team in excluded],
                         [team.pk for team in self.teams[2:7]])
