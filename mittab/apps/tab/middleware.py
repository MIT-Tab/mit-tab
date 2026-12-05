import re
from urllib.parse import urlsplit

from django.contrib.auth.views import LoginView
from django.http import HttpResponse, JsonResponse
from django.urls import Resolver404, resolve, reverse
from django.utils.cache import add_never_cache_headers
from django.utils.http import url_has_allowed_host_and_scheme

from mittab.apps.tab.auth_roles import (
    board_can_access_view,
    is_apda_board_access_open,
    is_apda_board_user,
    is_restricted_staff_user,
    restricted_staff_can_access_view,
    restricted_staff_landing_url,
)
from mittab.apps.tab.helpers import redirect_and_flash_info
from mittab.apps.tab.live_results import speaker_results_available
from mittab.apps.tab.views.tournament_todo_views import StaffLoginView
from mittab.apps.tab.tournament_start import is_start_tournament_wizard_complete
from mittab.libs.backup import is_backup_active

LOGIN_WHITELIST = ("/", "/public/", "/public/login/", "/public/pairings/",
                   "/public/missing-ballots/","/public/e-ballots/",
                   "/public/access-error/", "/404/", "/403/", "/500/",
                   "/public/teams/",
                   "/public/judges/",
                   "/public/team-rankings/",
                   "/public/speaker-rankings/",
                   "/public/ballots/",
                   "/public/outrounds/0/", "/public/outrounds/1/",
                   "/json", "/api/varsity-speaker-awards",
                   "/api/novice-speaker-awards", "/api/varsity-team-placements",
                   "/api/novice-team-placements", "/api/non-placing-teams",
                   "/api/new-debater-data", "/api/new-schools",
                   "/api/debater-counts", "/api/live-results", "/api/import-results",
                   "/favicon.ico", "/tournament-logo/")

EBALLOT_REGEX = re.compile(r"/public/e-ballots/\S+")
API_PATH_REQUIREMENTS = {
    "/api/varsity-speaker-awards": "speaker",
    "/api/novice-speaker-awards": "speaker",
}
API_ERROR_MESSAGES = {
    "speaker": "Speaker results not published",
    "team": "Team results not published",
    "shared": "Standings data not published",
}


class NoStoreSensitivePages:
    """Keep authentication, registration, and code-bearing responses private."""

    paths = (
        "/accounts",
        "/admin",
        "/download_judge_codes",
        "/public/e-ballots",
        "/public/login",
        "/public/staff-invite",
        "/registration",
        "/team_portal",
    )

    def __init__(self, get_response):
        self.get_response = get_response

    def __call__(self, request):
        response = self.get_response(request)
        if any(request.path_info == path or request.path_info.startswith(f"{path}/")
               for path in self.paths):
            add_never_cache_headers(response)
        return response


class Login:
    """This middleware requires a login for every view"""

    def __init__(self, get_response):
        self.get_response = get_response

    def __call__(self, request):
        path = request.path
        if request.user.is_authenticated and is_apda_board_user(request.user):
            try:
                view_name = resolve(path).view_name
            except Resolver404:
                view_name = None
            if not is_apda_board_access_open():
                if view_name in {"logout", "admin_logout"}:
                    return self.get_response(request)
                return HttpResponse(
                    "Board access opens near the end of inrounds.", status=403,
                    headers={"Cache-Control": "private, no-store"},
                )
            if not board_can_access_view(view_name, request.method):
                return redirect_and_flash_info(
                    request,
                    "APDA Board access is limited to APDA tools and public pages.",
                    path="/403/",
                )
            # Board membership takes precedence over any staff preset.
            response = self.get_response(request)
            if response.status_code >= 500:
                # Debug/profiler exception details must never reach board accounts.
                response = HttpResponse("Unable to complete this request.", status=500)
            response["Cache-Control"] = "private, no-store"
            return response

        wizard_path = reverse("start_tournament")
        wizard_exempt = (
            path == wizard_path
            or path.startswith((
                "/public/",
                "/static/",
                "/dynamic-media/",
                "/accounts/logout/",
                "/admin/logout/",
            ))
            or path in {"/favicon.ico", "/tournament-logo/"}
        )
        if (
            request.user.is_authenticated
            and request.user.is_superuser
            and not wizard_exempt
            and not is_start_tournament_wizard_complete()
        ):
            return redirect_and_flash_info(
                request,
                "Complete the tournament basics before using staff tools.",
                path=wizard_path,
            )

        should_store_return_to = (
            request.user.is_authenticated
            and request.method == "GET"
            and path != reverse("public_tab_cards")
            and not request.path.startswith("/api/")
            and request.headers.get("X-Requested-With") != "XMLHttpRequest"
        )
        if should_store_return_to:
            session_target = request.get_full_path()
            referer = request.META.get("HTTP_REFERER")
            if referer and url_has_allowed_host_and_scheme(
                referer,
                allowed_hosts={request.get_host()},
                require_https=request.is_secure(),
            ):
                parts = urlsplit(referer)
                referer_path = parts.path or "/"
                if parts.query:
                    referer_path = f"{referer_path}?{parts.query}"
                if referer_path != request.get_full_path():
                    session_target = referer_path
            request.session["_return_to"] = session_target

        whitelisted = (
            path in LOGIN_WHITELIST
            or path.startswith("/public/")
            or path.startswith("/registration/")
            or path.startswith("/team_portal/")
            or EBALLOT_REGEX.match(path)
        )

        if not whitelisted and request.user.is_anonymous:
            if request.POST:
                view = StaffLoginView.as_view()
                response = view(request)
                return response.render() if hasattr(response, "render") else response
            return redirect_and_flash_info(
                request,
                "You must be logged in to view that page",
                path=f"/public/login/?next={request.path}")

        if request.user.is_authenticated and is_restricted_staff_user(request.user):
            if path.startswith(("/static/", "/dynamic-media/")):
                return self.get_response(request)

            try:
                view_name = resolve(path).view_name
            except Resolver404:
                view_name = None

            landing_url = restricted_staff_landing_url(request.user)
            if path == "/" and landing_url != path:
                return redirect_and_flash_info(
                    request,
                    "Your staff account has limited access.",
                    path=landing_url,
                )

            can_access = restricted_staff_can_access_view(
                request.user,
                view_name,
                request.method,
            )
            if not can_access:
                return redirect_and_flash_info(
                    request,
                    "Your staff account does not have access to that page.",
                    path="/403/",
                )

        return self.get_response(request)


class TournamentStatusCheck:
    """Middleware to check tournament status for API endpoints."""

    def __init__(self, get_response):
        self.get_response = get_response

    def __call__(self, request):
        path = request.path
        if not path.startswith("/api/"):
            return self.get_response(request)

        requirement = API_PATH_REQUIREMENTS.get(path)
        if not requirement:
            return self.get_response(request)

        speaker_published = speaker_results_available()
        published_state = {
            "speaker": speaker_published,
        }

        if not published_state[requirement]:
            return JsonResponse(
                {"error": API_ERROR_MESSAGES[requirement]},
                status=423,
            )

        return self.get_response(request)


class FailoverDuringBackup:
    """
    Redirect traffic during a backup to a page which won't do any database
    reads/writes
    """

    def __init__(self, get_response):
        self.get_response = get_response

    def __call__(self, request):
        if is_backup_active():
            return HttpResponse(
                """
                A backup is in process. Try again in a few seconds.
                If you were submitting a form, you will need to re-submit it.
                """
            )
        return self.get_response(request)
