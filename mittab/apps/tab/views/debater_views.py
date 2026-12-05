from django.db.models import Prefetch, prefetch_related_objects
from django.shortcuts import render
from django.utils.text import slugify

from mittab.apps.tab.auth_roles import CAP_DATA_ENTRY, user_has_staff_capability
from mittab.apps.tab.forms import DebaterForm
from mittab.apps.tab.helpers import redirect_and_flash_error, \
    redirect_and_flash_success
from mittab.apps.tab.models import *
from mittab.libs import tab_logic
from mittab.libs.cacheing import cache_logic
from mittab.libs.tab_logic import rankings
from mittab.libs.errors import *


class SpeakerRankingEntry:
    """Tuple-compatible speaker row with display-only score columns."""

    def __init__(self, debater, speaks, ranks, team, tiebreaker, score_columns):
        self.debater = debater
        self.speaks = speaks
        self.ranks = ranks
        self.team = team
        self.tiebreaker = tiebreaker
        self.score_columns = score_columns
        self._tuple = (debater, speaks, ranks, team, tiebreaker)

    def __iter__(self):
        return iter(self._tuple)

    def __len__(self):
        return len(self._tuple)

    def __getitem__(self, index):
        return self._tuple[index]


def _speaker_score_columns(debater_stats):
    score_columns_by_stat = {
        rankings.SINGLE_ADJUSTED_SPEAKS: {
            "label": "Single adjusted",
            "speaks": debater_stats[rankings.SINGLE_ADJUSTED_SPEAKS],
            "ranks": debater_stats[rankings.SINGLE_ADJUSTED_RANKS],
        },
        rankings.SPEAKS: {
            "label": "Unadjusted",
            "speaks": debater_stats[rankings.SPEAKS],
            "ranks": debater_stats[rankings.RANKS],
        },
    }
    return [
        score_columns_by_stat[stat]
        for stat in debater_stats.get_stat_priority()
        if stat in score_columns_by_stat
    ]


def view_debaters(request):
    # Get a list of (id,debater_name) tuples
    c_debaters = [
        (
            debater.pk,
            debater.display,
            0,
            "",
            [group.name for group in debater.ranking_groups.all()],
        )
        for debater in Debater.objects.prefetch_related(
            Prefetch("ranking_groups", queryset=RankingGroup.objects.order_by("name"))
        )
    ]
    return render(
        request, "common/list_data.html", {
            "item_type": "debater",
            "title": "Viewing All Debaters",
            "item_list": c_debaters
        })


def view_debater(request, debater_id):
    debater_id = int(debater_id)
    try:
        debater = Debater.objects.get(pk=debater_id)
    except Debater.DoesNotExist:
        return redirect_and_flash_error(request, "No such debater")
    if request.method == "POST":
        form = DebaterForm(request.POST, instance=debater)
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "Debater name can't be validated. Probably a non-existent debater"
                )
            updated_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request, f"Debater {updated_name} updated successfully")
    else:
        rounds = []
        if request.user.is_superuser:
            rounds = RoundStats.objects.filter(debater=debater).select_related(
                "round__room", "round__chair"
            ).prefetch_related("round__judges").order_by("round__round_number", "pk")
            prefetch_related_objects(
                [debater], Prefetch("ranking_groups", queryset=RankingGroup.objects.order_by("pk"))
            )
        form = DebaterForm(instance=debater)
        teams = Team.objects.filter(debaters=debater).select_related(
            "school", "hybrid_school"
        )
        links = []
        if user_has_staff_capability(request.user, CAP_DATA_ENTRY):
            links.append((f"/debater/{debater_id}/delete/", "Delete"))
        team_schools = []
        has_hybrid_school = False
        for team in teams:
            links.append(
                (f"/team/{team.id}/", f"View {team.name}"))
            school_info = {"team": team, "school": team.school}
            if team.hybrid_school:
                school_info["hybrid_school"] = team.hybrid_school
                has_hybrid_school = True
            team_schools.append(school_info)

        return render(
            request, "tab/debater_detail.html", {
                "form": form,
                "debater_obj": debater,
                "links": links,
                "debater_rounds": rounds,
                "team_schools": team_schools,
                "has_hybrid_school": has_hybrid_school,
                "title": f"Viewing Debater: {debater.name}"
            })


def enter_debater(request):
    if request.method == "POST":
        form = DebaterForm(request.POST)
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "Debater name cannot be validated, most likely a duplicate debater"
                )
            created_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request,
                f"Debater {created_name} created successfully",
                path="/")
    else:
        form = DebaterForm()
    return render(request, "common/data_entry.html", {
        "form": form,
        "title": "Create Debater:"
    })


def delete_debater(request, debater_id):
    if not user_has_staff_capability(request.user, CAP_DATA_ENTRY):
        return redirect_and_flash_error(
            request,
            "You cannot delete debaters",
            path="/403/",
        )

    try:
        debater_id = int(debater_id)
        debater = Debater.objects.get(pk=debater_id)
        debater.delete()
    except Debater.DoesNotExist:
        return redirect_and_flash_error(request, "That debater does not exist")
    except Exception as exc:
        return redirect_and_flash_error(request, str(exc))
    return redirect_and_flash_success(request,
                                      "Debater deleted successfully",
                                      path="/")


def rank_debaters_ajax(request):
    return render(request, "tab/rank_debaters.html",
                  {"title": "Debater Rankings"})


@cache_logic.tabulation_cache_scope()
def get_speaker_rankings(request=None):
    speakers = tab_logic.rank_speakers()
    debaters = []
    for i, debater_stats in enumerate(speakers):
        tiebreaker = "N/A"
        if i != len(speakers) - 1:
            next_debater_stats = speakers[i + 1]
            tiebreaker_stat = debater_stats.get_tiebreaker(next_debater_stats)
            if tiebreaker_stat is not None:
                tiebreaker = tiebreaker_stat.name
            else:
                tiebreaker = "Tie not broken"
        debaters.append(SpeakerRankingEntry(
            debater_stats.debater,
            debater_stats[rankings.SPEAKS],
            debater_stats[rankings.RANKS],
            debater_stats.debater.team(),
            tiebreaker,
            _speaker_score_columns(debater_stats),
        ))

    nov_debaters = list(filter(lambda s: s[0].novice_status == Debater.NOVICE,
                               debaters))

    return debaters, nov_debaters


def rank_debaters(request):
    adjusted = int(bool(TabSettings.get(SPEAKER_SINGLE_ADJUSTED_RANKINGS_SETTING, 0)))
    debaters, nov_debaters = cache_logic.cache_tabulation_result(
        get_speaker_rankings,
        f"speaker_rankings:{adjusted}",
        request
    )

    ranking_group_tables = []
    ranking_groups = RankingGroup.objects.prefetch_related("debaters").order_by("name")
    for ranking_group in ranking_groups:
        debater_ids = {debater.id for debater in ranking_group.debaters.all()}
        grouped_debaters = [
            debater_entry for debater_entry in debaters
            if debater_entry[0].id in debater_ids
        ]
        if grouped_debaters:
            ranking_group_tables.append({
                "title": f"{ranking_group.name} Rankings",
                "anchor": f"debater-ranking-group-{slugify(ranking_group.name)}",
                "debaters": grouped_debaters,
            })

    return render(
        request, "tab/rank_debaters_component.html", {
            "debaters": debaters,
            "nov_debaters": nov_debaters,
            "debater_ranking_groups": ranking_group_tables,
            "title": "Speaker Rankings"
        })
