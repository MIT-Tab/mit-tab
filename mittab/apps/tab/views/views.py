import os
from uuid import UUID
from django.db import IntegrityError, transaction
from django.db.models import Q
from django.contrib import messages
from django.contrib.auth.decorators import permission_required
from django.contrib.auth import logout
from django.conf import settings
from django.core.paginator import Paginator
from django.http import (
    HttpResponse,
    HttpResponseBadRequest,
    HttpResponseForbidden,
    JsonResponse,
)
from django.views.decorators.http import require_GET, require_http_methods
from django.shortcuts import render, redirect, reverse
from django.core.management import call_command
import yaml

from mittab.apps.tab import forum_publication
from mittab.apps.tab.archive import ArchiveExporter
from mittab.apps.tab.auth_roles import (
    CAP_ADD_SCRATCHES,
    CAP_CHECKINS,
    CAP_DATA_ENTRY,
    CAP_VIEW_SCRATCHES,
    is_apda_board_user,
    user_has_staff_capability,
)
from mittab.apps.tab.black_rod_bundle import BlackRodBundleExporter
from mittab.apps.tab.checkin_history import (
    ENTITY_MODELS, RestoreConflict, apply_change, latest_change, restore_changes, undo_change,
)
from mittab.apps.tab.views.debater_views import get_speaker_rankings
from mittab.apps.tab.forms import (
    MiniRankingGroupForm,
    MiniRoomTagForm,
    DebaterApdaIdForm,
    PublicHomepageForm,
    RankingGroupForm,
    RoomTagForm,
    SchoolApdaIdForm,
    SchoolForm,
    RoomForm,
    UploadDataForm,
    UploadApdaCsvForm,
    ScratchForm,
    SettingsForm,
)
from mittab.apps.tab.helpers import redirect_and_flash_error, \
    redirect_and_flash_success
from mittab.apps.tab.models import *
from mittab.apps.tab.views.outround_pairing_views import create_forum_view_data
from mittab.libs.outround_tab_logic import get_break_sizes
from mittab.apps.tab.public_rankings import (
    get_all_ballot_round_settings,
    get_all_ranking_settings,
    get_paired_round_numbers,
    set_ballot_round_settings,
    set_ranking_settings,
)
from mittab.libs.cacheing import cache_logic
from mittab.libs.cacheing.public_cache import (
    invalidate_all_public_caches,
    invalidate_public_rankings_cache,
)
from mittab.libs.tab_logic import TabFlags
from mittab.libs.data_import import import_judges, import_rooms, import_teams, \
    import_scratches
from mittab.libs.data_import.apda_board_import import (
    import_apda_board_debaters_csv as import_apda_board_debaters_csv_file,
    import_apda_board_schools_csv as import_apda_board_schools_csv_file,
)
from mittab.libs.data_export.apda_board_export import (
    export_apda_board_debaters_csv as export_apda_board_debaters_csv_file,
    export_apda_board_schools_csv as export_apda_board_schools_csv_file,
)
from mittab.libs.data_export.roster_export import roster_rows
from mittab.libs.spreadsheets import ROSTER_KINDS, SpreadsheetError, spreadsheet_response
from mittab.libs.tab_logic.rankings import get_team_rankings


def index(request):
    if not request.user.is_authenticated:
        return redirect("public_home")
    if is_apda_board_user(request.user):
        return redirect("apda_board_home")

    schools_missing_apda_qs = School.objects.filter(
        Q(apda_id__isnull=True) | Q(apda_id=-1)
    )
    debaters_missing_apda_qs = Debater.objects.filter(
        Q(apda_id__isnull=True) | Q(apda_id=-1)
    )

    school_list = [(school.pk, school.name) for school in School.objects.all()]
    judge_list = [(judge.pk, judge.name) for judge in Judge.objects.all()]
    team_list = [(team.pk, team.display_backend)
                 for team in Team.objects.order_by("name", "id")]
    debater_list = [(debater.pk, debater.display)
                    for debater in Debater.objects.all()]
    room_list = [(room.pk, room.name) for room in Room.objects.all()]
    expected_finals = 1+ bool(TabSettings.get("nov_teams_to_break", 4))
    completed_finals = Outround.objects.filter(num_teams=2).exclude(
        victor=Outround.UNKNOWN
    ).count()

    number_teams = len(team_list)
    number_judges = len(judge_list)
    number_schools = len(school_list)
    number_debaters = len(debater_list)
    number_rooms = len(room_list)

    context = {
        "school_list": school_list,
        "judge_list": judge_list,
        "team_list": team_list,
        "debater_list": debater_list,
        "room_list": room_list,
        "expected_finals": expected_finals,
        "completed_finals": completed_finals,
        "number_teams": number_teams,
        "number_judges": number_judges,
        "number_schools": number_schools,
        "number_debaters": number_debaters,
        "number_rooms": number_rooms,
        "schools_missing_apda_ids": [
            school.pk for school in schools_missing_apda_qs
        ],
        "debaters_missing_apda_ids": [
            debater.pk for debater in debaters_missing_apda_qs
        ],
        "schools_missing_apda_count": schools_missing_apda_qs.count(),
        "debaters_missing_apda_count": debaters_missing_apda_qs.count(),
    }

    return render(request, "common/index.html", context)


def apda_board_home(request):
    if not is_apda_board_user(request.user):
        return redirect("index")

    schools_missing_apda_qs = School.objects.filter(
        Q(apda_id__isnull=True) | Q(apda_id=-1)
    )
    debaters_missing_apda_qs = Debater.objects.filter(
        Q(apda_id__isnull=True) | Q(apda_id=-1)
    )

    context = {
        "school_list": [(school.pk, school.name) for school in School.objects.all()],
        "debater_list": [
            (debater.pk, debater.display) for debater in Debater.objects.all()
        ],
        "schools_missing_apda_ids": [school.pk for school in schools_missing_apda_qs],
        "debaters_missing_apda_ids": [
            debater.pk for debater in debaters_missing_apda_qs
        ],
        "schools_missing_apda_count": schools_missing_apda_qs.count(),
        "debaters_missing_apda_count": debaters_missing_apda_qs.count(),
    }
    return render(request, "apda_board/home.html", context)


def export_apda_board_schools_csv(request):
    if not is_apda_board_user(request.user):
        return redirect("index")

    extension = request.GET.get("format", "csv")
    if extension not in {"csv", "xls", "xlsx"}:
        return HttpResponseBadRequest(
            "Unsupported export format. Choose csv, xls, or xlsx."
        )
    try:
        return export_apda_board_schools_csv_file(extension)
    except (SpreadsheetError, ValueError):
        return HttpResponseBadRequest(
            "Could not export APDA IDs. Check cell text "
            "and spreadsheet format limits, "
            "or try another download format."
        )


def export_apda_board_debaters_csv(request):
    if not is_apda_board_user(request.user):
        return redirect("index")

    extension = request.GET.get("format", "csv")
    if extension not in {"csv", "xls", "xlsx"}:
        return HttpResponseBadRequest(
            "Unsupported export format. Choose csv, xls, or xlsx."
        )
    try:
        return export_apda_board_debaters_csv_file(extension)
    except (SpreadsheetError, ValueError):
        return HttpResponseBadRequest(
            "Could not export APDA IDs. Check cell text "
            "and spreadsheet format limits, "
            "or try another download format."
        )


def import_apda_board_schools_csv(request):
    if not is_apda_board_user(request.user):
        return redirect("index")
    if request.method != "POST":
        return redirect("apda_board_home")

    form = UploadApdaCsvForm(request.POST, request.FILES)
    if not form.is_valid():
        return redirect_and_flash_error(
            request,
            "Please upload a CSV, XLS, or XLSX spreadsheet for school APDA IDs.",
            path=reverse("apda_board_home"),
        )

    try:
        updated_count, ignored_count = import_apda_board_schools_csv_file(
            form.cleaned_data["file"]
        )
    except SpreadsheetError as exc:
        return redirect_and_flash_error(
            request, str(exc), path=reverse("apda_board_home")
        )
    return redirect_and_flash_success(
        request,
        f"Imported school APDA IDs. Updated {updated_count}; ignored {ignored_count}.",
        path=reverse("apda_board_home"),
    )


def import_apda_board_debaters_csv(request):
    if not is_apda_board_user(request.user):
        return redirect("index")
    if request.method != "POST":
        return redirect("apda_board_home")

    form = UploadApdaCsvForm(request.POST, request.FILES)
    if not form.is_valid():
        return redirect_and_flash_error(
            request,
            "Please upload a CSV, XLS, or XLSX spreadsheet for debater APDA IDs.",
            path=reverse("apda_board_home"),
        )

    try:
        updated_count, ignored_count = import_apda_board_debaters_csv_file(
            form.cleaned_data["file"]
        )
    except SpreadsheetError as exc:
        return redirect_and_flash_error(
            request, str(exc), path=reverse("apda_board_home")
        )
    return redirect_and_flash_success(
        request,
        f"Imported debater APDA IDs. Updated {updated_count}; ignored {ignored_count}.",
        path=reverse("apda_board_home"),
    )


def apda_board_school_detail(request, school_id):
    if not is_apda_board_user(request.user):
        return redirect("index")

    school = School.objects.filter(pk=int(school_id)).first()
    if not school:
        return redirect_and_flash_error(request, "School not found")

    if request.method == "POST":
        form = SchoolApdaIdForm(request.POST, instance=school)
        if form.is_valid():
            School.objects.filter(pk=school.pk).update(apda_id=form.cleaned_data["apda_id"])
            return redirect_and_flash_success(
                request,
                f"APDA ID updated for {school.name}.",
                path=reverse("apda_board_school_detail", args=[school.id]),
            )
    else:
        form = SchoolApdaIdForm(instance=school)

    teams = Team.objects.filter(school=school).prefetch_related("debaters")
    hybrid_teams = Team.objects.filter(hybrid_school=school).prefetch_related("debaters")

    return render(
        request,
        "apda_board/school_detail.html",
        {
            "form": form,
            "school_obj": school,
            "school_teams": teams,
            "school_hybrid_teams": hybrid_teams,
            "title": f"APDA Board: {school.name}",
        },
    )


def apda_board_debater_detail(request, debater_id):
    if not is_apda_board_user(request.user):
        return redirect("index")

    debater = Debater.objects.filter(pk=int(debater_id)).first()
    if not debater:
        return redirect_and_flash_error(request, "Debater not found")

    if request.method == "POST":
        form = DebaterApdaIdForm(request.POST, instance=debater)
        if form.is_valid():
            Debater.objects.filter(pk=debater.pk).update(apda_id=form.cleaned_data["apda_id"])
            return redirect_and_flash_success(
                request,
                f"APDA ID updated for {debater.name}.",
                path=reverse("apda_board_debater_detail", args=[debater.id]),
            )
    else:
        form = DebaterApdaIdForm(instance=debater)

    teams = Team.objects.filter(debaters=debater).select_related("school", "hybrid_school")
    return render(
        request,
        "apda_board/debater_detail.html",
        {
            "form": form,
            "debater_obj": debater,
            "teams": teams,
            "title": f"APDA Board: {debater.name}",
        },
    )


def tab_logout(request, *args):
    logout(request)
    return redirect_and_flash_success(request,
                                      "Successfully logged out",
                                      path="/")


def render_403(request, *args, **kwargs):
    response = render(request, "common/403.html")
    response.status_code = 403
    return response


def render_404(request, *args, **kwargs):
    response = render(request, "common/404.html")
    response.status_code = 404
    return response


def render_500(request, *args, **kwargs):
    response = render(request, "common/500.html")
    response.status_code = 500
    return response


# View for manually adding scratches
def add_scratch(request):
    if request.method == "POST":
        form = ScratchForm(request.POST)
        can_view_scratches = user_has_staff_capability(
            request.user,
            CAP_VIEW_SCRATCHES,
        )
        if form.is_valid():
            try:
                with transaction.atomic():
                    form.save(actor=request.user)
            except IntegrityError:
                if not Scratch.objects.filter(
                    team_id=form.cleaned_data["team"], judge_id=form.cleaned_data["judge"],
                ).exists():
                    raise
                if can_view_scratches:
                    return redirect_and_flash_error(request, "This scratch already exists.")
            return redirect_and_flash_success(
                request,
                "Scratch created successfully" if can_view_scratches else "Scratch submitted.",
                path=None if can_view_scratches else reverse("add_scratch"),
            )
    else:
        form = ScratchForm(initial={"scratch_type": 0})
    return render(request, "common/data_entry.html", {
        "title": "Adding Scratch",
        "form": form
    }, status=422 if request.method == "POST" else 200)


#### BEGIN SCHOOL ###
# Three views for entering, viewing, and editing schools
def view_schools(request):
    # Get a list of (id,school_name) tuples
    c_schools = [(s.pk, s.name, 0, "") for s in School.objects.all()]
    return render(
        request, "common/list_data.html", {
            "item_type": "school",
            "title": "Viewing All Schools",
            "item_list": c_schools
        })


def view_school(request, school_id):
    school_id = int(school_id)
    try:
        school = School.objects.get(pk=school_id)
    except School.DoesNotExist:
        return redirect_and_flash_error(request, "School not found")
    if request.method == "POST":
        form = SchoolForm(request.POST, instance=school)
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "School name cannot be validated, most likely a non-existent school"
                )
            updated_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request, f"School {updated_name} updated successfully")
    else:
        form = SchoolForm(instance=school)
        links = [(f"/school/{school_id}/delete/", "Delete")]

        teams = Team.objects.filter(school=school).prefetch_related("debaters")
        hybrid_teams = Team.objects.filter(
            hybrid_school=school
        ).prefetch_related("debaters")
        judges = Judge.objects.filter(schools=school)

        return render(
            request, "tab/school_detail.html", {
                "form": form,
                "links": links,
                "school_teams": teams,
                "school_hybrid_teams": hybrid_teams,
                "school_judges": judges,
                "title": f"Viewing School: {school.name}"
            })


def enter_school(request):
    if request.method == "POST":
        form = SchoolForm(request.POST)
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "School name cannot be validated, most likely a duplicate school"
                )
            created_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request,
                f"School {created_name} created successfully",
                path="/")
    else:
        form = SchoolForm()
    return render(request, "common/data_entry.html", {
        "form": form,
        "title": "Create School"
    })


def delete_school(request, school_id):
    if not user_has_staff_capability(request.user, CAP_DATA_ENTRY):
        return redirect("/403/")

    error_msg = None
    try:
        school_id = int(school_id)
        school = School.objects.get(pk=school_id)
        school.delete()
    except School.DoesNotExist:
        error_msg = "That school does not exist"
    except Exception as e:
        error_msg = str(e)
    if error_msg:
        return redirect_and_flash_error(request, error_msg)
    return redirect_and_flash_success(request,
                                      "School deleted successfully",
                                      path="/")


#### END SCHOOL ###


#### BEGIN ROOM ###
def view_rooms(request):
    def flags(room):
        result = 0
        if room.rank == 0:
            result |= TabFlags.ROOM_ZERO_RANK
        else:
            result |= TabFlags.ROOM_NON_ZERO_RANK
        return result

    all_flags = [[TabFlags.ROOM_ZERO_RANK, TabFlags.ROOM_NON_ZERO_RANK]]
    all_rooms = [(room.pk, room.name, flags(room),
                  TabFlags.flags_to_symbols(flags(room)))
                 for room in Room.objects.all()]
    filters, symbol_text = TabFlags.get_filters_and_symbols(all_flags)
    return render(
        request, "common/list_data.html", {
            "item_type": "room",
            "title": "Viewing All Rooms",
            "item_list": all_rooms,
            "symbol_text": symbol_text,
            "filters": filters
        })


def view_room(request, room_id):
    rounds = []
    outrounds = []
    room_id = int(room_id)
    try:
        room = Room.objects.get(pk=room_id)
    except Room.DoesNotExist:
        return redirect_and_flash_error(request, "Room not found")
    if request.method == "POST":
        form = RoomForm(
            request.POST,
            instance=room,
            allow_checkins=user_has_staff_capability(request.user, CAP_CHECKINS),
        )
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "Room name cannot be validated, most likely a non-existent room"
                )
            updated_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request, f"School {updated_name} updated successfully")
    else:
        form = RoomForm(
            instance=room,
            allow_checkins=user_has_staff_capability(request.user, CAP_CHECKINS),
        )

        # Get all rounds that happened in this room with related judges
        rounds = Round.objects.filter(room=room).select_related(
            "gov_team", "opp_team", "chair").prefetch_related("judges").order_by("round_number", "pk")

        # Get all outrounds that happened in this room with related judges
        outrounds = Outround.objects.filter(room=room).select_related(
            "gov_team", "opp_team", "chair").prefetch_related("judges").order_by("pk")

    return render(request, "tab/room_detail.html", {
        "form": form,
        "links": [(f"/room/{room_id}/delete/", "Delete")],
        "room_rounds": rounds,
        "room_outrounds": outrounds,
        "title": f"Viewing Room: {room.name}"
    })


def delete_room(request, room_id):
    if not user_has_staff_capability(request.user, CAP_DATA_ENTRY):
        return redirect("/403/")

    try:
        room_id = int(room_id)
        room = Room.objects.get(pk=room_id)
        room.delete()
    except Room.DoesNotExist:
        return redirect_and_flash_error(request, "That room does not exist")
    except Exception as e:
        return redirect_and_flash_error(request, str(e))
    return redirect_and_flash_success(request,
                                      "Room deleted successfully",
                                      path="/")


def enter_room(request):
    if request.method == "POST":
        form = RoomForm(request.POST)
        if form.is_valid():
            try:
                form.save()
            except ValueError:
                return redirect_and_flash_error(
                    request,
                    "Room name cannot be validated, most likely a duplicate room"
                )
            created_name = form.cleaned_data["name"]
            return redirect_and_flash_success(
                request,
                f"Room {created_name} created successfully",
                path="/")
    else:
        form = RoomForm()
    return render(request, "common/data_entry.html", {
        "form": form,
        "title": "Create Room"
    })


CHECKIN_TAB_FRAGMENTS = {
    "team": "team",
    "judge": "judge",
    "judge_expected": "judge-expected",
    "room": "room",
}


CHECKIN_TAB_NAMES = {
    "team": "Teams",
    "judge": "Judges",
    "judge_expected": "Expected Judges",
    "room": "Rooms",
}


def checkin_history_page(request, entity_type, *, conflict=False):
    if entity_type not in ENTITY_MODELS:
        return HttpResponseBadRequest()
    if is_apda_board_user(request.user) or not user_has_staff_capability(
        request.user, CAP_CHECKINS,
    ):
        return HttpResponseForbidden()

    history = BulkCheckInChange.objects.filter(entity_type=entity_type)
    page = Paginator(history, 25).get_page(request.GET.get("page"))
    entries = [
        (change, sorted({rnd for _, rnd in change.cells if rnd is not None}))
        for change in page
    ]
    target = request.GET.get("before")
    preview = None
    if target:
        try:
            preview = restore_changes(entity_type, UUID(target))
        except (ValueError, RestoreConflict):
            conflict = True

    return render(request, "batch_check_in/history.html", {
        "entity_type": entity_type,
        "tab_name": CHECKIN_TAB_NAMES[entity_type],
        "tab_id": CHECKIN_TAB_FRAGMENTS[entity_type],
        "page": page,
        "entries": entries,
        "target": target,
        "preview": preview,
        "conflict": conflict,
    }, status=409 if conflict else 200)


def bulk_check_in(request):
    if request.method != "POST":
        return JsonResponse({"success": True})
    if is_apda_board_user(request.user) or not user_has_staff_capability(
        request.user, CAP_CHECKINS,
    ):
        return HttpResponseForbidden()

    entity_type = request.POST.get("entity_type")
    action = request.POST.get("action")
    entity_ids = {int(value) for value in request.POST.getlist("entity_ids[]")
                  if value.isdecimal()}

    if action == "restore":
        if entity_type not in ENTITY_MODELS:
            return HttpResponseBadRequest()
        try:
            change_id = UUID(request.POST.get("change_id", ""))
            stats = restore_changes(
                entity_type, change_id, confirmed_head=request.POST.get("head", ""),
            )
        except (ValueError, RestoreConflict):
            return checkin_history_page(request, entity_type, conflict=True)
        messages.success(request, f"Reversed {stats['edits']} check-in edits.")
        return redirect(f"{reverse('batch_checkin')}#{CHECKIN_TAB_FRAGMENTS[entity_type]}")

    if action == "undo":
        if entity_type in ENTITY_MODELS and undo_change(
            entity_type, request.POST.get("change_id"),
        ):
            return JsonResponse({"success": True})
        return JsonResponse({"success": False}, status=409)

    if not entity_ids:
        return JsonResponse({"success": True})
    if entity_type not in ENTITY_MODELS or action not in {"check_in", "check_out"}:
        return JsonResponse({"success": False}, status=400)

    rounds = {None} if entity_type == "team" else {
        int(value) for value in request.POST.getlist("rounds[]") if value.isdecimal()
    }
    change = apply_change(entity_type, entity_ids, rounds, action == "check_in") if rounds else None
    response = {"success": True}
    if request.POST.get("include_undo"):
        response["undo"] = ({
            "id": str(change.token),
            "count": len(change.cells),
        } if change else None)
    return JsonResponse(response)


@permission_required("tab.scratch.can_delete", login_url="/403/")
def delete_scratch(request, _item_id, scratch_id):
    try:
        scratch_id = int(scratch_id)
        scratch = Scratch.objects.get(pk=scratch_id)
        scratch.delete()
    except Scratch.DoesNotExist:
        return redirect_and_flash_error(
            request,
            "This scratch does not exist, please try again with a valid id.")
    return redirect_and_flash_success(request,
                                      "Scratch deleted successfully",
                                      path="/")


def view_scratches(request):
    # Get a list of (id,school_name) tuples
    c_scratches = [(s.team_id, str(s), 0, "")
                   for s in Scratch.objects.select_related("team", "judge").order_by("id")]
    return render(
        request, "common/list_data.html", {
            "item_type": "team",
            "title": "Viewing All Scratches for Teams",
            "item_list": c_scratches,
            "scoped_scratch_links": not request.user.is_superuser,
        })

def get_settings_from_yaml():

    settings_dir = os.path.join(settings.BASE_DIR, "settings")

    all_settings = []
    setting_dict = {}
    categories = []

    for filename in sorted(os.listdir(settings_dir)):
        yaml_file = os.path.join(settings_dir, filename)

        with open(yaml_file, "r", encoding="utf-8") as stream:
            data = yaml.safe_load(stream)

        category_info = data["category"]
        category_settings = data["settings"]

        category_id = category_info.get("id")

        categories.append(category_info)
        setting_dict[category_id] = []

        for setting in category_settings:
            all_settings.append(setting)
            setting_dict[category_id].append(setting["name"])

    if all_settings:
        stored_settings = {
            ts.key: ts.value if ts.value_string is None else ts.value_string
            for ts in TabSettings.objects.filter(
                key__in=(setting["name"] for setting in all_settings)
            )
        }
        for setting in all_settings:
            stored_value = stored_settings.get(setting["name"])
            # The form shows YAML defaults for missing rows, so it needs to
            # know which ones still have to be written on save.
            setting["persisted"] = stored_value is not None
            if stored_value is None:
                # Keep the YAML default for missing settings
                # For choice fields with empty string default, this means it stays unset
                continue
            if setting.get("type") == "boolean":
                setting["value"] = stored_value == 1
            else:
                setting["value"] = stored_value

    categories.sort(key=lambda x: x.get("order", 999))

    return all_settings, setting_dict, categories

### SETTINGS VIEWS ###


def _tab_settings_form(data, registration_config):
    yaml_settings, setting_dict, categories = get_settings_from_yaml()
    form = SettingsForm(
        data, settings=yaml_settings,
        disc_scratches_open=bool(registration_config and registration_config.disc_scratches_open),
    )
    return form, setting_dict, categories


@permission_required("tab.tab_settings.can_change", login_url="/403/")
def settings_form(request):
    from mittab.apps.registration.models import RegistrationConfig

    if request.method == "POST":
        config = RegistrationConfig.get_or_create_active()
        with transaction.atomic():
            config = RegistrationConfig.objects.select_for_update().get(pk=config.pk)
            form, setting_dict, categories = _tab_settings_form(request.POST, config)
            if form.is_valid():
                form.save()
                transaction.on_commit(invalidate_all_public_caches)
                return redirect_and_flash_success(
                    request,
                    "Tab settings updated!",
                    path=reverse("settings_form")
                )
    else:
        form, setting_dict, categories = _tab_settings_form(
            None, RegistrationConfig.get_active(),
        )

    categories_with_fields = [
        {
            **category,
            "fields": [form[f"setting_{sname}"] for
                       sname in setting_dict[category["id"]]]
        }
        for category in categories
    ]

    return render(
        request, "tab/settings_form.html", {
            "form": form,
            "categories": categories_with_fields,
            "title": "Tab Settings"
        })


@permission_required("tab.tab_settings.can_change", login_url="/403/")
def public_homepage(request):
    # Local import to avoid a circular import between the tab and registration
    # apps at module load.
    from mittab.apps.registration.models import InfoLink, InfoText

    if request.method == "POST":
        form = PublicHomepageForm(request.POST, request.FILES)
        if form.is_valid():
            form.save()
            invalidate_all_public_caches()
            return redirect_and_flash_success(
                request,
                "Public homepage updated!",
                path=reverse("public_homepage"),
            )
    else:
        form = PublicHomepageForm()

    return render(
        request,
        "tab/public_homepage.html",
        {
            "form": form,
            "info_links": list(InfoLink.objects.all()),
            "info_texts": list(InfoText.objects.all()),
            "title": "Public Homepage",
        },
    )


@require_GET
def export_roster(request, kind, extension):
    # Check board membership before broader staff/superuser privileges.
    if is_apda_board_user(request.user) or not user_has_staff_capability(
        request.user, CAP_DATA_ENTRY
    ):
        return HttpResponseForbidden("Roster exports require data entry access.")
    if kind == "scratches" and not user_has_staff_capability(
        request.user, CAP_VIEW_SCRATCHES
    ):
        return HttpResponseForbidden(
            "Scratch exports require permission to view scratches."
        )
    if kind not in ROSTER_KINDS or extension not in {"csv", "xls", "xlsx"}:
        return HttpResponseBadRequest(
            "Choose teams, judges, rooms, or scratches and csv, xls, or xlsx."
        )
    headers, rows = roster_rows(kind)
    try:
        return spreadsheet_response(kind, extension, headers, rows)
    except (SpreadsheetError, ValueError):
        return HttpResponseBadRequest(
            "Could not export spreadsheet. Check cell text "
            "and spreadsheet format limits, "
            "or try another download format."
        )


def upload_data(request):
    team_info = {"errors": [], "uploaded": False}
    judge_info = {"errors": [], "uploaded": False}
    room_info = {"errors": [], "uploaded": False}
    allow_scratch_import = (
        user_has_staff_capability(request.user, CAP_ADD_SCRATCHES) or
        user_has_staff_capability(request.user, CAP_VIEW_SCRATCHES)
    )
    scratch_info = {"errors": [], "uploaded": False} if allow_scratch_import else None

    if request.method == "POST":
        form = UploadDataForm(
            request.POST,
            request.FILES,
            allow_scratches=allow_scratch_import,
        )
        if form.is_valid():
            if "team_file" in request.FILES:
                team_info["errors"] = import_teams.import_teams(
                    request.FILES["team_file"], created_by=request.user)
                team_info["uploaded"] = True
            if "judge_file" in request.FILES:
                judge_info["errors"] = import_judges.import_judges(
                    request.FILES["judge_file"], created_by=request.user)
                judge_info["uploaded"] = True
            if "room_file" in request.FILES:
                room_info["errors"] = import_rooms.import_rooms(
                    request.FILES["room_file"])
                room_info["uploaded"] = True
            if allow_scratch_import and "scratch_file" in request.FILES:
                scratch_info["errors"] = import_scratches.import_scratches(
                    request.FILES["scratch_file"], created_by=request.user)
                scratch_info["uploaded"] = True

        scratch_errors = scratch_info["errors"] if scratch_info else []
        if form.is_valid() and not team_info["errors"] + judge_info["errors"] + \
                room_info["errors"] + scratch_errors:
            return redirect_and_flash_success(request,
                                              "Data imported successfully")
    else:
        form = UploadDataForm(allow_scratches=allow_scratch_import)
    return render(
        request,
        "common/data_upload.html",
        {
            "form": form,
            "title": "Upload Input Files",
            "team_info": team_info,
            "judge_info": judge_info,
            "room_info": room_info,
            "scratch_info": scratch_info,
            "can_export_scratches": user_has_staff_capability(
                request.user, CAP_VIEW_SCRATCHES
            ),
            "export_kinds": ["teams", "judges", "rooms"],
            "export_formats": ["xlsx", "xls", "csv"],
        },
    )


def force_cache_refresh(request):
    key = request.GET.get("key", "")

    if key in {"team_rankings_private", "team_rankings", "speaker_rankings"}:
        cache_logic.invalidate_tabulation_cache()
    else:
        cache_logic.invalidate_cache(key)

    redirect_to = request.GET.get("next", "/")

    return redirect_and_flash_success(request,
                                      "Refreshed!",
                                      path=redirect_to)


@permission_required("tab.tab_settings.can_change", login_url="/403/")
def generate_archive(request):
    tournament_name = request.META["SERVER_NAME"].split(".")[0]
    filename = tournament_name + ".xml"

    xml = ArchiveExporter(tournament_name).export_tournament()

    response = HttpResponse(xml, content_type="text/xml; charset=utf-8")
    response["Content-Length"] = len(xml)
    response["Content-Disposition"] = f"attachment; filename={filename}"
    return response


def generate_black_rod_bundle(request):
    # Allow access for users with tab_settings.can_change permission or APDA board users
    if not (
        request.user.has_perm("tab.tab_settings.can_change")
        or is_apda_board_user(request.user)
    ):
        return redirect("/403/")

    tournament_name = request.META["SERVER_NAME"].split(".")[0]
    filename = tournament_name + "-black-rod-bundle.json"

    bundle = BlackRodBundleExporter(tournament_name).export_tournament()

    response = HttpResponse(bundle, content_type="application/json; charset=utf-8")
    response["Content-Length"] = len(bundle.encode("utf-8"))
    response["Content-Disposition"] = f"attachment; filename={filename}"
    return response


@permission_required("tab.tab_settings.can_change", login_url="/403")
def simulate_round(request):
    enviornment = os.environ.get("MITTAB_ENV")
    if enviornment in ("development", "test-deployment"):
        call_command("simulate_rounds")
        return redirect_and_flash_success(request, "Simulated round")
    return redirect_and_flash_error(request, "Simulated rounds are disabled")

def room_tag(request, tag_id=None):
    tag = None
    if tag_id is not None:
        tag = RoomTag.objects.filter(pk=tag_id).first()

    if request.method == "POST":
        # _method is a hidden field used to simulate DELETE requests
        if request.POST.get("_method") == "DELETE":
            if tag is not None:
                tag.delete()
                return redirect_and_flash_success(request, "Tag deleted successfully")
            return redirect_and_flash_error(request, "Tag does not exist")

        form = RoomTagForm(request.POST, instance=tag)

        if not form.is_valid():
            return redirect_and_flash_error(request, "Error saving tag.")
        priority = form.cleaned_data.get("priority")
        if priority < 0 or priority > 100:
            return redirect_and_flash_error(request,
                                            "Priority must be between 0 and 100.")
        tag_instance = form.save()
        path = reverse("manage_room_tags")
        message = (
            f"Tag {tag_instance.tag} "
            f"{'updated' if tag else 'created'} successfully"
        )
        return redirect_and_flash_success(request, message,
                                          path=path)

    form = RoomTagForm(instance=tag)
    return render(request, "common/data_entry.html", {
        "form": form,
        "links": [],
        "tag_obj": tag,
        "title": f"Viewing Tag: {tag.tag}" if tag else "Create New Tag"
    })

def manage_room_tags(request):
    if request.method == "POST":
        return room_tag(request)
    form = MiniRoomTagForm(request.POST or None)
    room_tags = RoomTag.objects.all().order_by("-priority")
    return render(request, "pairing/manage_room_tags.html",
                  {"room_tags": room_tags,
                   "form": form})


def ranking_group(request, group_id=None):
    group = None
    if group_id is not None:
        group = RankingGroup.objects.filter(pk=group_id).first()

    if request.method == "POST":
        if request.POST.get("_method") == "DELETE":
            if group is not None:
                group.delete()
                return redirect_and_flash_success(
                    request, "Ranking group deleted successfully"
                )
            return redirect_and_flash_error(request, "Ranking group does not exist")

        form = RankingGroupForm(request.POST, instance=group)
        if not form.is_valid():
            return redirect_and_flash_error(request, "Error saving ranking group.")

        ranking_group_instance = form.save()
        path = reverse("manage_ranking_groups")
        message = (
            f"Ranking group {ranking_group_instance.name} "
            f"{'updated' if group else 'created'} successfully"
        )
        return redirect_and_flash_success(request, message, path=path)

    form = RankingGroupForm(instance=group)
    return render(
        request,
        "common/data_entry.html",
        {
            "form": form,
            "links": [],
            "title": f"Viewing Ranking Group: {group.name}" if group else "Create Ranking Group",
        },
    )


def manage_ranking_groups(request):
    if request.method == "POST":
        return ranking_group(request)
    form = MiniRankingGroupForm(request.POST or None)
    ranking_groups = RankingGroup.objects.all().order_by("name")
    return render(
        request,
        "pairing/manage_ranking_groups.html",
        {"ranking_groups": ranking_groups, "form": form},
    )

def batch_checkin(request):
    if "history" in request.GET:
        return checkin_history_page(request, request.GET["history"])

    round_numbers = list([i + 1 for i in range(TabSettings.get("tot_rounds"))])
    all_round_numbers = round_numbers + [0]

    team_data = [
        {
            "entity": t,
            "school": t.school,
            "debaters": t.debaters_display,
            "checked_in": t.checked_in,
            "expected_checkins": [],
        }
        for t in Team.objects.prefetch_related("school", "debaters").all()
    ]

    judges = Judge.objects.prefetch_related("checkin_set", "expected_checkins", "schools")
    judge_data = []
    expected_judge_data = []

    for j in judges:
        checkin_rounds = {c.round_number for c in j.checkin_set.all()}
        expected_rounds = {c.round_number for c in j.expected_checkins.all()}
        checkins = [rn in checkin_rounds for rn in all_round_numbers]
        expected_flags = [rn in expected_rounds for rn in all_round_numbers]

        judge_row = {
            "entity": j,
            "schools": j.schools.all(),
            "checkins": checkins,
            "expected_checkins": expected_flags,
        }
        judge_data.append(judge_row)

        judge_expected_row = {
            "entity": j,
            "schools": j.schools.all(),
            "checkins": expected_flags,
            "expected_checkins": expected_flags,
        }
        expected_judge_data.append(judge_expected_row)

    room_data = [
        {"entity": r,
         "checkins": [rn in {c.round_number for c in r.roomcheckin_set.all()}
                      for rn in all_round_numbers],
         "expected_checkins": [],
         }
        for r in Room.objects.prefetch_related("roomcheckin_set")
    ]

    def column_counts(rows):
        counts = [0] * len(all_round_numbers)
        for row in rows:
            for idx, checked in enumerate(row["checkins"]):
                if checked:
                    counts[idx] += 1
        return counts

    judge_counts = column_counts(judge_data)
    expected_judge_counts = column_counts(expected_judge_data)
    room_counts = column_counts(room_data)

    def round_count_data(counts):
        return [{
            "index": round_number,
            "round_number": round_number,
            "count": counts[idx]
        } for idx, round_number in enumerate(round_numbers)]

    judge_round_counts = round_count_data(judge_counts)
    expected_judge_round_counts = round_count_data(expected_judge_counts)
    room_round_counts = round_count_data(room_counts)

    return render(request, "batch_check_in/check_in.html", {
        "checkin_undo": {kind: latest_change(kind) for kind in ENTITY_MODELS},
        "team_data": team_data,
        "team_headers": ["School", "Team", "Debater Names"],
        "judge_data": judge_data,
        "judge_expectation_data": expected_judge_data,
        "judge_headers": ["School", "Judge"],
        "room_data": room_data,
        "room_headers": ["Room"],
        "round_numbers": round_numbers,
        "checkin_round_numbers": all_round_numbers,
        "team_total_count": len(team_data),
        "team_checked_in_count": sum(1 for t in team_data if t["checked_in"]),
        "judge_total_count": len(judge_data),
        "room_total_count": len(room_data),
        "judge_round_counts": judge_round_counts,
        "judge_expectation_round_counts": expected_judge_round_counts,
        "room_round_counts": room_round_counts,
        "judge_outround_count": judge_counts[-1] if judge_counts else 0,
        "judge_expectation_outround_count": (
            expected_judge_counts[-1] if expected_judge_counts else 0
        ),
        "room_outround_count": room_counts[-1] if room_counts else 0,
    })


@permission_required("tab.tab_settings.can_change", login_url="/403/")
def public_rankings_control(request):
    tot_rounds = int(TabSettings.get("tot_rounds", 0) or 0)

    if request.method == "POST":
        validation_errors = []
        ranking_settings = get_all_ranking_settings()
        for ranking in ranking_settings:
            slug = ranking["slug"]
            is_public = bool(request.POST.get(f"{slug}_public"))
            include_speaks = bool(request.POST.get(f"{slug}_include_speaks"))
            raw_max_visible = (request.POST.get(f"{slug}_max_visible") or "").strip()
            if raw_max_visible:
                try:
                    parsed_max_visible = int(raw_max_visible)
                except (TypeError, ValueError):
                    parsed_max_visible = ranking["max_visible"]
                    validation_errors.append(
                        f"Invalid max visible value for {ranking['label']}. "
                        "Keeping the previous value."
                    )
            else:
                parsed_max_visible = ranking["max_visible"]
            max_visible = max(1, parsed_max_visible)

            up_to_round = ranking.get("up_to_round") or 0
            raw_up_to_round = (request.POST.get(f"{slug}_up_to_round") or "").strip()
            if raw_up_to_round:
                try:
                    up_to_round = int(raw_up_to_round)
                except (TypeError, ValueError):
                    validation_errors.append(
                        f"Invalid 'up to round' value for {ranking['label']}. "
                        "Keeping the previous value."
                    )

            set_ranking_settings(
                slug,
                public=is_public,
                include_speaks=include_speaks,
                max_visible=max_visible,
                up_to_round=up_to_round,
            )

        for round_number in range(1, tot_rounds + 1):
            set_ballot_round_settings(
                round_number,
                visible=bool(request.POST.get(f"round_{round_number}_visible")),
                include_speaks=bool(
                    request.POST.get(f"round_{round_number}_include_speaks")
                ),
                include_ranks=bool(
                    request.POST.get(f"round_{round_number}_include_ranks")
                ),
            )

        invalidate_public_rankings_cache()
        for message_text in validation_errors:
            messages.warning(request, message_text)
        messages.success(request, "Public rankings settings saved.")
        return redirect("public_rankings_control")

    ranking_settings = get_all_ranking_settings()
    ballot_settings = get_all_ballot_round_settings(tot_rounds)
    paired_rounds = get_paired_round_numbers()

    return render(
        request,
        "rankings/public_rankings_control.html",
        {
            "ranking_settings": ranking_settings,
            "ballot_settings": ballot_settings,
            "tot_rounds": tot_rounds,
            "paired_rounds": paired_rounds,
        },
    )


@require_http_methods(["GET", "HEAD", "POST"])
def forum_post(request):
    can_publish = (
        forum_publication.publication_enabled()
        and request.user.is_superuser
        and not is_apda_board_user(request.user)
    )
    if request.method == "POST" and not can_publish:
        return HttpResponseForbidden()

    dinos, confirmation = forum_publication.dino_roster()
    missing_finals = forum_publication.finals_missing() if can_publish else []
    if request.method == "POST":
        if missing_finals:
            messages.error(request, " ".join(missing_finals))
            return redirect("forum_post")
        if request.POST.get("confirm_dinos") != confirmation:
            messages.error(request, "The dino judge list changed. Review the current list before posting.")
            return redirect("forum_post")
        try:
            url = forum_publication.publish_results(forum_publication.results_body(_forum_results(dinos)))
        except forum_publication.ForumPublicationError as error:
            messages.error(request, str(error))
            return redirect("forum_post")
        TabSettings.set("forum_results_url", url)
        messages.success(request, "Results posted to the APDA Forum.")
        return redirect("forum_post")

    context = _forum_results(dinos)
    if can_publish:
        context.update(
            can_publish_forum_results=True,
            forum_confirmation=confirmation,
            forum_missing_finals=missing_finals,
            forum_results_url=TabSettings.get("forum_results_url", ""),
            forum_publication_id=settings.APDA_FORUM_PUBLICATION_ID,
        )
    return render(request, "tab/forum_post.html", context)


def _forum_results(dinos):

    # Get top debaters (limiting to top 10)
    varsity_debaters, nov_debaters = get_speaker_rankings(None)
    nov_debaters = nov_debaters[:min(10, len(nov_debaters))]
    varsity_debaters = varsity_debaters[:min(10, len(varsity_debaters))]

    # Get qualifying teams and debaters
    qualifying_teams = Team.objects.prefetch_related("debaters").annotate(
        num_rounds=models.Count("gov_team", distinct=True) +
        models.Count("opp_team", distinct=True)
    ).filter(
        num_rounds__gte=3
    )

    qualifying_novices = Debater.objects.filter(
        team__in=qualifying_teams,
        novice_status=True
    )

    team_count = qualifying_teams.count()
    novice_count = qualifying_novices.count()

    # Get team rankings and calculate breaking teams
    varsity_teams, nov_teams = get_team_rankings(None)
    var_teams_to_break, nov_teams_to_break = get_break_sizes()

    varsity_teams = varsity_teams[:var_teams_to_break]

    # Calculate novice teams that made varsity break
    novice_teams_in_varsity_break = sum(
        1 for team in nov_teams if team in varsity_teams
    )
    novice_teams = nov_teams[:nov_teams_to_break + novice_teams_in_varsity_break]

    # Get outround data
    varsity_outs = create_forum_view_data(0)
    novice_outs = create_forum_view_data(1)

    # Determine champions
    novice_champ = None
    varsity_champ = None

    finals = Outround.objects.filter(num_teams=2)
    varsity_finals = finals.filter(type_of_round=0).first()
    novice_finals = finals.filter(type_of_round=1).first()

    if varsity_finals and varsity_finals.victor:
        varsity_champ = (varsity_finals.gov_team if varsity_finals.victor % 2 == 1
                         else varsity_finals.opp_team)

    if novice_finals and novice_finals.victor:
        novice_champ = (novice_finals.gov_team if novice_finals.victor % 2 == 1
                        else novice_finals.opp_team)

    return {
        "dinos": dinos,
        "nov_debaters": nov_debaters,
        "varsity_debaters": varsity_debaters,
        "team_count": team_count,
        "novice_count": novice_count,
        "varsity_teams": varsity_teams,
        "novice_teams": novice_teams,
        "novice_outs": novice_outs["results"],
        "varsity_outs": varsity_outs["results"],
        "novice_champ": novice_champ,
        "varsity_champ": varsity_champ,
    }
