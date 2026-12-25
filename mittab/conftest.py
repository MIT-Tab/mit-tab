import pytest
from django.conf import settings
from django.test import override_settings

# The registration tests need this too.
from mittab.libs.tests.conftest import clear_django_caches_between_tests  # pylint: disable=unused-import


@pytest.fixture(scope="session", autouse=True)
def private_file_cache(tmp_path_factory):
    """settings.py names one cache folder for the whole machine.

    Every test clears it, so two test runs at once would wipe each other's settings.
    """
    location = str(tmp_path_factory.mktemp("django-cache"))
    filesystem = {**settings.CACHES["filesystem"], "LOCATION": location}
    with override_settings(CACHES={**settings.CACHES, "filesystem": filesystem}):
        yield
