#!/usr/bin/env python3
"""Collect webpack output and the locked Django admin assets for Rust."""

import filecmp
import json
import sys
from pathlib import Path

import django
from django.conf import settings
from django.core.management import call_command


def verify_bundles(assets, destination):
    """Check the exact filenames the Rust templates will request."""
    manifest = json.loads((assets.parent / "webpack-stats.json").read_text())
    chunks = manifest["chunks"]
    if manifest.get("status") != "done" or not any(
        name.endswith(".js") for name in chunks.get("main", [])
    ):
        raise SystemExit("Webpack did not finish building the main JavaScript bundle")
    for files in chunks.values():
        for name in files:
            relative = Path("webpack_bundles") / name
            source, collected = assets / relative, destination / relative
            if not source.is_file() or not collected.is_file():
                raise SystemExit(f"Missing webpack asset: {relative}")
            if not filecmp.cmp(source, collected, shallow=False):
                raise SystemExit(f"Stale webpack asset: {relative}")


def main():
    """Use the same finder order as the Django application."""
    assets, destination = (Path(path).resolve() for path in sys.argv[1:])
    settings.configure(
        INSTALLED_APPS=(
            "django.contrib.admin.apps.SimpleAdminConfig",
            "django.contrib.auth",
            "django.contrib.contenttypes",
            "django.contrib.staticfiles",
        ),
        STATIC_URL="/static/",
        STATIC_ROOT=destination,
        STATICFILES_DIRS=(assets,),
    )
    django.setup()
    call_command("collectstatic", interactive=False)
    verify_bundles(assets, destination)


if __name__ == "__main__":
    main()
