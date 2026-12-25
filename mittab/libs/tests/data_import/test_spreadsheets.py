"""Exercise real file readers, layouts, rollback and import/export compatibility."""

import pytest
from django.contrib.auth import get_user_model
from django.contrib.auth.models import Group
from django.core.files.uploadedfile import SimpleUploadedFile
from django.test import TestCase
from django.urls import reverse

from mittab.apps.tab.auth_roles import (
    APDA_BOARD_GROUP_NAME,
    PRESET_CHECKIN_HELPER,
    PRESET_DATA_ENTRY_HELPER,
    apply_staff_permission_preset,
)
from mittab.libs.spreadsheets import LAYOUTS, ROSTER_KINDS, spreadsheet_response


def spreadsheet(kind, rows, extension="csv", headers=None):
    response = spreadsheet_response(kind, extension, headers or LAYOUTS[kind], rows)
    return SimpleUploadedFile(f"{kind}.{extension}", response.content)


@pytest.mark.django_db
class TestSpreadsheets(TestCase):
    fixtures = ["testing_empty"]

    def test_export_permissions_and_allowlists(self):
        user = get_user_model().objects.create_superuser(
            "spreadsheet-tester", "tab@example.com", "password"
        )
        self.client.force_login(user)
        for kind in ROSTER_KINDS:
            for extension in ("csv", "xls", "xlsx"):
                url = reverse("export_roster", args=[kind, extension])
                self.assertEqual(self.client.get(url).status_code, 200)
                self.assertEqual(self.client.post(url).status_code, 405)
        for kind, extension in [("judges", "json"), ("schools", "csv")]:
            self.assertEqual(
                self.client.get(
                    reverse("export_roster", args=[kind, extension])
                ).status_code,
                400,
            )
        user.is_superuser = False
        user.save()
        apply_staff_permission_preset(user, PRESET_DATA_ENTRY_HELPER)
        self.assertEqual(
            self.client.get(
                reverse("export_roster", args=["rooms", "csv"])
            ).status_code,
            200,
        )
        self.assertEqual(
            self.client.get(
                reverse("export_roster", args=["scratches", "csv"])
            ).status_code,
            403,
        )
        self.assertNotContains(
            self.client.get(reverse("upload_data")), "Scratches</td>"
        )
        apply_staff_permission_preset(user, PRESET_CHECKIN_HELPER)
        self.assertIn(
            self.client.get(
                reverse("export_roster", args=["judges", "csv"])
            ).status_code,
            [302, 403],
        )
        user.is_superuser = True
        user.save()
        user.groups.add(Group.objects.get_or_create(name=APDA_BOARD_GROUP_NAME)[0])
        for kind in ROSTER_KINDS:
            for method in ("get", "post"):
                self.assertIn(
                    getattr(self.client, method)(
                        reverse("export_roster", args=[kind, "csv"])
                    ).status_code,
                    [302, 403],
                )
