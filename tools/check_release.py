"""Check that the version in pyproject.toml is ready to release.

    git ls-remote --tags origin | python3 tools/check_release.py >> "$GITHUB_OUTPUT"

Prints `tag` and `notes` as GitHub Actions outputs, or stops with the reason.
"""
from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

TYPES = ("feat", "bugfix", "perf", "deps", "docs", "chore", "security")


class NotReady(Exception):
    pass


def numbers(tag: str) -> tuple[int, ...] | None:
    match = re.fullmatch(r"v([0-9]+)\.([0-9]+)\.([0-9]+)", tag)
    return tuple(map(int, match.groups())) if match else None


def changelog_section(changelog: str, version: str) -> list[str]:
    found = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", changelog, re.M | re.S)
    lines = found[1].splitlines() if found else []
    return [line for line in lines if line.strip() and not re.match(r"\[[^\]]+\]: https?://\S+$", line)]


def check(pyproject: str, lock: str, cargo: str, cargo_lock: str, readme: str, changelog: str, tags) -> tuple[str, str]:
    version = tomllib.loads(pyproject)["project"]["version"]
    tag = f"v{version}"
    if not numbers(tag):
        raise NotReady(f"version {version} must be x.y.z")
    newest = max(filter(numbers, tags), key=numbers, default=None)
    if newest and numbers(tag) <= numbers(newest):
        raise NotReady(f"{tag} is not newer than {newest}. Raise version in pyproject.toml")
    if next(p["version"] for p in tomllib.loads(lock)["package"] if p["name"] == "giffy") != version:
        raise NotReady("uv.lock has another giffy version. Run uv lock")
    if tomllib.loads(cargo)["package"]["version"] != version:
        raise NotReady(f"Cargo.toml has another version. Set it to {version}")
    if next(p["version"] for p in tomllib.loads(cargo_lock)["package"] if p["name"] == "giffy") != version:
        raise NotReady("Cargo.lock has another giffy version. Run cargo check")
    installed = re.findall(r"git\+\S*?chrxsluu/giffy(?:\.git)?(?:@([\w.-]*\w))?", readme)
    files = re.findall(r"chrxsluu/giffy/releases/(?:expanded_assets|download)/([^/\s\"'<*]*)", readme)
    installed += [version.rstrip(")]}`.,;:!?") for version in files]
    installed += re.findall(r"chrxsluu/giffy/releases/(latest)/download", readme)
    if set(installed) != {tag}:
        raise NotReady(f"README.md must install giffy@{tag} everywhere, found {[ref or 'no version' for ref in installed]}")
    notes = changelog_section(changelog, version)
    if not notes:
        raise NotReady(f"CHANGELOG.md has no section for {version}")
    untyped = [line for line in notes if not re.match(rf"- ({'|'.join(TYPES)}): ", line)]
    if untyped:
        raise NotReady(f"CHANGELOG.md lines must start with {', '.join(f'{t}:' for t in TYPES)}. Fix: {untyped[0]}")
    return tag, "\n".join(notes)


if __name__ == "__main__":
    root = Path(__file__).parent.parent
    files = [(root / name).read_text() for name in ("pyproject.toml", "uv.lock", "Cargo.toml", "Cargo.lock", "README.md", "CHANGELOG.md")]
    try:
        tag, notes = check(*files, tags=re.findall(r"refs/tags/(\S+)$", sys.stdin.read(), re.M))
    except NotReady as reason:
        sys.exit(f"::error::{reason}")
    print(f"tag={tag}\nnotes<<END_OF_NOTES\n{notes}\nEND_OF_NOTES")
