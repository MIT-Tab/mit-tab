import re
from pathlib import Path

from django.conf import settings

ROOT = Path(settings.BASE_DIR)
TEMPLATES = ROOT / "mittab" / "templates"


def test_pages_load_main_before_the_bundles_built_on_it():
    """Bundles with `dependOn: "main"` do nothing, silently, on a page without main."""
    config = (ROOT / "webpack.config.js").read_text(encoding="utf-8")
    dependents = re.findall(r'(\w+)\s*:\s*\{[^{}]*dependOn:\s*"main"', config)
    assert "publicDisplay" in dependents

    pages = 0
    for template in TEMPLATES.rglob("*.html"):
        source = template.read_text(encoding="utf-8")
        used = [
            source.index(tag) for name in dependents
            for tag in (f"render_bundle '{name}'", f'render_bundle "{name}"') if tag in source
        ]
        if not used:
            continue
        pages += 1
        parent = re.search(r'{%\s*extends\s+"([^"]+)"', source)
        assert parent, f"{template.name} needs a base template that loads main"
        base = (TEMPLATES / parent.group(1)).read_text(encoding="utf-8")
        main = base.find("render_bundle 'main'")
        assert 0 <= main < base.find("{% block extra_head %}"), (
            f"{parent.group(1)} must load main before extra_head for {template.name}"
        )
        assert source.find("block extra_head") < min(used), (
            f"{template.name} must load the bundle inside extra_head"
        )
    assert pages
