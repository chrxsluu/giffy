import importlib.util
from pathlib import Path

import pytest

ROOT = Path(__file__).parent.parent
spec = importlib.util.spec_from_file_location("check_release", ROOT / "tools" / "check_release.py")
check_release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_release)

INSTALL = 'uv add "giffy @ git+https://github.com/chrxsluu/giffy@{}"\n'
CHANGELOG = """# Changelog

## [Unreleased]

## [0.2.0] - 2026-12-22

- feat: something new.
- docs: explained.

## [0.1.1] - 2026-11-15

- docs: older.

[Unreleased]: https://github.com/chrxsluu/giffy/compare/v0.2.0...HEAD
"""


def release(version="0.2.0", lock="0.2.0", readme=INSTALL.format("v0.2.0"), changelog=CHANGELOG, tags=("v0.1.0", "v0.1.1")):
    return check_release.check(f'[project]\nname = "giffy"\nversion = "{version}"\n',
                               f'[[package]]\nname = "giffy"\nversion = "{lock}"\n', readme, changelog, tags)


def test_a_proper_release_gives_its_tag_and_notes():
    assert release() == ("v0.2.0", "- feat: something new.\n- docs: explained.")


def test_links_at_the_end_are_not_part_of_the_oldest_notes():
    older = CHANGELOG.replace("[0.2.0] - 2026-12-22", "[0.3.0] - 2026-12-23").replace("[0.1.1]", "[0.2.0]")
    assert release(changelog=older) == ("v0.2.0", "- docs: older.")


def test_versions_compare_as_numbers():
    tags = ("v0.2.0", "v0.9.0")
    changelog = CHANGELOG.replace("[0.2.0]", "[0.10.0]")
    assert release("0.10.0", "0.10.0", INSTALL.format("v0.10.0"), changelog, tags)[0] == "v0.10.0"


@pytest.mark.parametrize("change,message", [
    (dict(tags=("v0.2.0",)), "not newer than v0.2.0"),
    (dict(tags=("v0.1.0", "v0.3.0")), "not newer than v0.3.0"),
    (dict(version="0.9.1", tags=("v0.9.0", "v0.10.0")), "not newer than v0.10.0"),
    (dict(version="0.2.0rc1"), "x.y.z"),
    (dict(lock="0.1.1"), "uv lock"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("v0.1.1")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("main")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("v0.2.0rc1")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.replace("giffy@", "giffy.git@").format("v0.1.1")), "README"),
    (dict(readme="No install command.\n"), "README"),
    (dict(changelog=CHANGELOG.replace("[0.2.0]", "[0.2.1]")), "no section"),
    (dict(changelog=CHANGELOG.replace("- feat: something new.\n- docs: explained.\n", "")), "no section"),
    (dict(changelog=CHANGELOG.replace("- feat: something", "- something")), "must start with"),
    (dict(changelog=CHANGELOG.replace("- docs: explained.", "[breaking]: renamed an argument.")), "must start with"),
])
def test_a_bad_release_is_refused(change, message):
    with pytest.raises(check_release.NotReady, match=message):
        release(**change)


def test_this_repo_passes_apart_from_being_released_already():
    check_release.check(*((ROOT / name).read_text() for name in ("pyproject.toml", "uv.lock", "README.md", "CHANGELOG.md")), tags=())
