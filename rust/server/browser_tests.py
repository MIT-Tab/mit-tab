"""Opt in with pytest -p rust.server.browser_tests mittab/libs/tests/web."""

import pytest


@pytest.fixture(autouse=True)
def native_browser_server(request, django_db_setup, django_db_blocker, settings, tmp_path, monkeypatch):
    """Run the existing Chrome workflows against the real Rust HTTP listener.

    Django still loads the fixtures and checks the results in the same private
    test database. Python mocks cannot affect the Rust process, so redirect its
    external requests to a loopback fixture and disable outbound delivery.
    """
    from django.db import connection
    from django.test import LiveServerTestCase

    if request.cls is None or not issubclass(request.cls, LiveServerTestCase):
        yield
        return

    from rust.server.test_django_parity import mock_registration_directory, rust_command, rust_server

    settings.CACHES = {
        **settings.CACHES,
        "filesystem": {**settings.CACHES["filesystem"], "LOCATION": str(tmp_path / "cache")},
    }
    monkeypatch.delenv("MITTAB_MYSQLDUMP", raising=False)
    backups = {"BACKUP_STORAGE": "LOCAL", "BACKUP_PREFIX": str(tmp_path / "backups")}
    with django_db_blocker.unblock():
        prepared = rust_command("migrate", connection.settings_dict["NAME"], overrides=backups)
        assert prepared.returncode == 0, prepared.stderr
        with connection.cursor() as cursor:
            # Django's flush skips native sessions between fixtures.
            cursor.execute("DELETE FROM mittab_rust_session")

    roster = getattr(request.cls, "roster", [])
    with mock_registration_directory(rosters={123: roster}) as directory:
        with rust_server(session_key_configured=False, overrides={
            **backups,
            "BLACK_ROD_API_BASE_URL": directory,
            "BLACK_ROD_PRIVATE_API_TOKEN": "",
            "MITTAB_SCHOOL_DIRECTORY_URL": "",
            "MITTAB_DATABASE_POOL_SIZE": "2",
        }) as port:
            monkeypatch.setattr(request.cls, "live_server_url", f"http://127.0.0.1:{port}")
            yield
