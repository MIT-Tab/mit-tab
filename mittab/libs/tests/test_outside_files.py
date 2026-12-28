"""Pages must show without waiting for servers that other companies run."""
from hashlib import sha256
from pathlib import Path
import re

import pytest

ROOT = Path(__file__).resolve().parents[3]
STYLES = ROOT / "assets/css"
ICON_SOURCES = {
    "assets/js": "*.js",
    "mittab/apps": "*.py",
    "mittab/templates": "*.html",
    "rust/server/src": "*.rs",
    "rust/server/templates": "*.html",
}


def test_every_icon_in_use_has_its_rule():
    styles = (STYLES / "icons.scss").read_text()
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


def test_the_icon_font_matches_the_list():
    codes = re.findall(
        r'^  "[^"]+": "\\([0-9a-f]+)"', (STYLES / "icons.scss").read_text(), re.M
    )
    font = (STYLES / "_icon-font.scss").read_text()
    fonts = re.findall(r'base64,([^"]+)"', font)
    assert codes and len(fonts) == 2
    check = sha256(" ".join([*sorted(codes), *fonts]).encode()).hexdigest()
    assert f"// {check}\n" in font, "Run bin/update-icon-font"


@pytest.mark.parametrize("name", ["base/__normal", "base/__wide", "public/home"])
def test_shared_pages_do_not_wait_for_outside_files(name):
    page = (ROOT / f"mittab/templates/{name}.html").read_text()
    outside = re.findall(r"<(?:link|script)\b[^>]*https?://[^>]*>", page)
    assert [tag for tag in outside if 'media="print" onload' not in tag] == []
    for path in STYLES.rglob("*.scss"):
        styles = path.read_text()
        if path.name != "bracket.scss":  # only the bracket page loads this one
            assert not re.search(r"""url\(["']?(https?:)?//""", styles), path.name
        if path.name not in {"icons.scss", "_icon-font.scss"}:
            # The font only holds icons from the list in icons.scss.
            assert not re.search(r"Font Awesome|\\f[0-9a-f]{3}\b", styles), path.name
