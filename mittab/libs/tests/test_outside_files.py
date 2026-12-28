"""Pages must show without waiting for servers that other companies run."""
from pathlib import Path
import re

import pytest

ROOT = Path(__file__).resolve().parents[3]
ICON_SOURCES = {
    "assets/js": "*.js",
    "mittab/apps": "*.py",
    "mittab/templates": "*.html",
    "rust/server/src": "*.rs",
    "rust/server/templates": "*.html",
}


def test_every_icon_in_use_has_its_rule():
    styles = (ROOT / "assets/css/icons.scss").read_text()
    listed = {f"fa-{name}" for name in re.findall(r'^  "([^"]+)": "\\', styles, re.M)}
    listed.update(re.findall(r"^\.(fa-\w+) ", styles, re.M))
    used = {
        name for folder, pattern in ICON_SOURCES.items()
        for path in (ROOT / folder).rglob(pattern)
        # A name built from parts gives a bare "fa-" here, which no rule matches.
        for name in re.findall(r"\bfa-[a-z0-9-]*", path.read_text())
    }
    assert "fa-eye-slash" in used
    assert used - listed == set()


@pytest.mark.parametrize("name", ["base/__normal", "base/__wide", "public/home"])
def test_shared_pages_do_not_wait_for_outside_files(name):
    page = (ROOT / f"mittab/templates/{name}.html").read_text()
    outside = re.findall(r"<(?:link|script)\b[^>]*https?://[^>]*>", page)
    assert [tag for tag in outside if 'media="print" onload' not in tag] == []
    for styles in (ROOT / "assets/css").rglob("*.scss"):
        if styles.name != "bracket.scss":  # only the bracket page loads this one
            assert "@import url(" not in styles.read_text(), styles.name
