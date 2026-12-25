import importlib.util
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).parent.parent
spec = importlib.util.spec_from_file_location("check_release", ROOT / "tools" / "check_release.py")
check_release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_release)

INSTALL = 'uv add "giffy @ git+https://github.com/chrxsluu/giffy@{}"\n'
WHEELS = "pip install --find-links https://github.com/chrxsluu/giffy/releases/expanded_assets/{} giffy\n"
CHANGELOG = """# Changelog

## [Unreleased]

## [0.2.0] - 2026-12-22

- feat: something new.
- docs: explained.

## [0.1.1] - 2026-11-15

- docs: older.

[Unreleased]: https://github.com/chrxsluu/giffy/compare/v0.2.0...HEAD
"""


def release(version="0.2.0", lock="0.2.0", cargo=None, cargo_lock=None, readme=INSTALL.format("v0.2.0"), changelog=CHANGELOG, tags=("v0.1.0", "v0.1.1")):
    return check_release.check(f'[project]\nname = "giffy"\nversion = "{version}"\n',
                               f'[[package]]\nname = "giffy"\nversion = "{lock}"\n',
                               f'[package]\nname = "giffy"\nversion = "{cargo or version}"\n',
                               f'[[package]]\nname = "giffy"\nversion = "{cargo_lock or version}"\n', readme, changelog, tags)


def test_a_proper_release_gives_its_tag_and_notes():
    assert release() == ("v0.2.0", "- feat: something new.\n- docs: explained.")


def test_links_at_the_end_are_not_part_of_the_oldest_notes():
    older = CHANGELOG.replace("[0.2.0] - 2026-12-22", "[0.3.0] - 2026-12-23").replace("[0.1.1]", "[0.2.0]")
    assert release(changelog=older) == ("v0.2.0", "- docs: older.")


def test_versions_compare_as_numbers():
    tags = ("v0.2.0", "v0.9.0")
    changelog = CHANGELOG.replace("[0.2.0]", "[0.10.0]")
    assert release("0.10.0", "0.10.0", readme=INSTALL.format("v0.10.0"), changelog=changelog, tags=tags)[0] == "v0.10.0"


@pytest.mark.parametrize("change", [
    dict(readme=INSTALL.format("v0.2.0") + "Install (git+https://github.com/chrxsluu/giffy@v0.2.0), as in giffy@v0.2.0.\n"),
    dict(readme=INSTALL.format("v0.2.0") + "Or git+https://github.com/chrxsluu/giffy@v0.2.0.\n"),
    dict(readme=INSTALL.format("v0.2.0") + WHEELS.format("v0.2.0")),
    dict(readme=INSTALL.format("v0.2.0") + "".join(f"See {a}https://github.com/chrxsluu/giffy/releases/expanded_assets/v0.2.0{b}\n" for a, b in ["()", "``", (" ", "."), ("**", "**"), ('<a href="', '">files</a>')])),
    dict(readme=INSTALL.format("v0.2.0") + "See the [0.1.1 notes](https://github.com/chrxsluu/giffy/releases/tag/v0.1.1) and the [newest release](https://github.com/chrxsluu/giffy/releases/latest).\n"),
    dict(readme=INSTALL.format("v0.2.0") + "curl -LO https://github.com/chrxsluu/giffy/releases/download/v0.2.0/giffy-x86_64-unknown-linux-gnu.tar.gz\n"),
    dict(readme=INSTALL.replace("giffy@", "giffy.git@").format("v0.2.0")),
    dict(tags=("v0.1.1", "12.0.0", "x9.0.0", "nightly")),
])
def test_harmless_differences_are_accepted(change):
    assert release(**change)[0] == "v0.2.0"


@pytest.mark.parametrize("change,message", [
    (dict(tags=("v0.2.0",)), "not newer than v0.2.0"),
    (dict(tags=("v0.1.0", "v0.3.0")), "not newer than v0.3.0"),
    (dict(version="0.9.1", tags=("v0.9.0", "v0.10.0")), "not newer than v0.10.0"),
    (dict(version="0.2.0rc1"), "x.y.z"),
    (dict(version="0.2.\u0661"), "x.y.z"),
    (dict(lock="0.1.1"), "uv lock"),
    (dict(cargo="0.1.1"), "Cargo.toml"),
    (dict(cargo_lock="0.1.1"), "Cargo.lock"),
    (dict(readme=INSTALL.format("v0.2.0") + WHEELS.format("v0.1.1")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + "https://github.com/chrxsluu/giffy/releases/download/v0.1.1/giffy.tar.gz"), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + "https://github.com/chrxsluu/giffy/releases/latest/download/giffy.tar.gz"), "README"),
    *[(dict(readme=INSTALL.format("v0.2.0") + f"https://github.com/chrxsluu/giffy/releases/download/{version}/giffy.tar.gz"), "README")
      for version in ("$VERSION", "${TAG}", "<version>", "v0.2.0+old", "")],
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("v0.1.1")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("main")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + INSTALL.format("v0.2.0rc1")), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + "uv add git+https://github.com/chrxsluu/giffy --tag v0.1.1"), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + "pip install git+ssh://git@github.com:chrxsluu/giffy.git@v0.1.1"), "README"),
    (dict(readme=INSTALL.format("v0.2.0") + "pip install git+https://github.com/chrxsluu/giffy"), "README"),
    (dict(readme="No install command.\n"), "README"),
    (dict(changelog=CHANGELOG.replace("[0.2.0]", "[0.2.1]")), "no section"),
    (dict(changelog=CHANGELOG.replace("- feat: something new.\n- docs: explained.\n", "")), "no section"),
    (dict(changelog=CHANGELOG.replace("- feat: something", "- something")), "must start with"),
    (dict(changelog=CHANGELOG.replace("- docs: explained.", "[breaking]: renamed an argument.")), "must start with"),
    (dict(changelog=CHANGELOG.replace("- docs: explained.", "[breaking]: https://example.com renamed an argument.")), "must start with"),
])
def test_a_bad_release_is_refused(change, message):
    with pytest.raises(check_release.NotReady, match=message):
        release(**change)


def run_on_this_repo(remote_tags):
    lines = "".join(f"0123abc\trefs/tags/{tag}\n" for tag in remote_tags)
    return subprocess.run([sys.executable, ROOT / "tools" / "check_release.py"], input=lines, capture_output=True, text=True)


def test_the_command_prints_this_repo_s_tag_and_notes():
    done = run_on_this_repo(["v0.1.0", "v0.1.0^{}"])
    assert done.returncode == 0, done.stderr
    tag, start, *notes, end = done.stdout.splitlines()
    assert tag.startswith("tag=v") and notes and (start, end) == ("notes<<END_OF_NOTES", "END_OF_NOTES")


def test_the_command_reads_the_tags_that_exist():
    done = run_on_this_repo(["v0.1.0", "v99.0.0", "v99.0.0^{}"])
    assert done.returncode == 1 and done.stdout == "" and "::error::" in done.stderr and "not newer than v99.0.0" in done.stderr
