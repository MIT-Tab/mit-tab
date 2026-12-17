import hashlib
import json
import time
from functools import wraps
from uuid import uuid4

from django.conf import settings
from django.contrib.messages.storage.cookie import CookieStorage
from django.core.cache import caches
from django.utils.cache import add_never_cache_headers, patch_vary_headers

PUBLIC_CACHE_ALIAS = getattr(settings, "PUBLIC_VIEW_CACHE_ALIAS", "public")


def build_cache_key(view_name, kwargs):
    normalized_kwargs = tuple(sorted((kwargs or {}).items()))
    payload = {
        "view": view_name,
        "kwargs": normalized_kwargs,
    }
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":"))
    digest = hashlib.sha256(raw.encode("utf-8")).hexdigest()
    return f"pv:{view_name}:{digest}"


def _generation_key(view_name, division=None):
    if division is not None:
        return f"pv:{view_name}:{division}:generation"
    return f"pv:{view_name}:generation"


def _get_generation(cache, view_name, kwargs=None):
    division = (
        (kwargs or {}).get("type_of_round", 0)
        if view_name == "outround_pretty_pair"
        else None
    )
    return cache.get_or_set(
        _generation_key(view_name, division), lambda: uuid4().hex, timeout=None,
    )


def _invalidate_views(*view_names, division=None):
    # In-flight renders can only write under the generation they started with.
    cache = caches[PUBLIC_CACHE_ALIAS]
    for view_name in view_names:
        cache.set(_generation_key(view_name, division), uuid4().hex, timeout=None)


def cache_public_view(timeout=60):
    """Cache public, anonymous responses with a short edge lifetime."""
    stale_extension = max(timeout, 30)
    lock_timeout = max(30, timeout // 2)
    cache_control_header = "public, max-age=10, s-maxage=10, must-revalidate"

    def decorator(view_func):
        def fresh_response(request, args, kwargs, cache, cache_key, now):
            response = view_func(request, *args, **kwargs)
            if (response.status_code != 200 or response.cookies
                    or request.META.get("CSRF_COOKIE_NEEDS_UPDATE")
                    or response.has_header("Cache-Control")):
                add_never_cache_headers(response)
                return response

            response["Cache-Control"] = cache_control_header
            patch_vary_headers(response, ("Cookie",))
            cache.set(
                cache_key,
                {"response": response, "expires_at": now + timeout},
                timeout + stale_extension,
            )
            return response

        @wraps(view_func)
        def wrapper(request, *args, **kwargs):
            if (request.method not in {"GET", "HEAD"} or request.GET
                    or request.user.is_authenticated
                    or settings.SESSION_COOKIE_NAME in request.COOKIES
                    or CookieStorage.cookie_name in request.COOKIES):
                response = view_func(request, *args, **kwargs)
                add_never_cache_headers(response)
                return response

            cache = caches[PUBLIC_CACHE_ALIAS]
            cache_kwargs = {
                **kwargs,
                "_cache_generation": _get_generation(cache, view_func.__name__, kwargs),
            }
            cache_key = build_cache_key(view_func.__name__, cache_kwargs)
            cached_entry = cache.get(cache_key)
            now = time.time()

            if cached_entry is None:
                return fresh_response(request, args, kwargs, cache, cache_key, now)
            if cached_entry["expires_at"] > now:
                return cached_entry["response"]

            lock_key = f"{cache_key}:lock"
            if cache.add(lock_key, True, lock_timeout):
                try:
                    return fresh_response(request, args, kwargs, cache, cache_key, now)
                finally:
                    cache.delete(lock_key)
            return cached_entry["response"]

        return wrapper

    return decorator


def invalidate_inround_public_pairings_cache(*_args, **_kwargs):
    """Invalidate current and historical pairings across all web workers."""
    _invalidate_views("pretty_pair", "missing_ballots", "public_home")


def invalidate_outround_public_pairings_cache(type_of_round, *_args, **_kwargs):
    _invalidate_views("outround_pretty_pair", division=type_of_round)
    _invalidate_views("public_home", "cached_public_tab_cards")


def invalidate_public_tab_cards_cache(*_args, **_kwargs):
    """Advance the cache generation for public tab cards."""
    _invalidate_views("cached_public_tab_cards")


def invalidate_public_judges_cache(*_args, **_kwargs):
    _invalidate_views("public_view_judges")


def invalidate_public_teams_cache(*_args, **_kwargs):
    _invalidate_views("public_view_teams")


def invalidate_public_rankings_cache(*_args, **_kwargs):
    _invalidate_views(
        "rank_teams_public", "public_speaker_rankings", "public_ballots", "public_home",
    )


def invalidate_public_motions_cache(*_args, **_kwargs):
    _invalidate_views("public_motions")


def invalidate_all_public_caches(*_args, **_kwargs):
    _invalidate_views(
        "pretty_pair", "missing_ballots", "public_home", "public_view_judges",
        "public_view_teams", "rank_teams_public", "public_speaker_rankings",
        "public_ballots", "public_motions", "cached_public_tab_cards",
    )
    for type_of_round in (0, 1):
        _invalidate_views("outround_pretty_pair", division=type_of_round)
