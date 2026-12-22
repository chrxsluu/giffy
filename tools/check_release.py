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


def numbers(version: str) -> tuple[int, ...] | None:
    return tuple(map(int, version.split("."))) if re.fullmatch(r"\d+\.\d+\.\d+", version) else None


def changelog_section(changelog: str, version: str) -> list[str]:
    found = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", changelog, re.M | re.S)
    lines = found[1].splitlines() if found else []
    return [line for line in lines if line.strip() and not re.match(r"\[[^\]]+\]: https?://", line)]


def check(pyproject: str, lock: str, readme: str, changelog: str, tags) -> tuple[str, str]:
    version = tomllib.loads(pyproject)["project"]["version"]
    tag = f"v{version}"
    if not numbers(version):
        raise NotReady(f"version {version} must be x.y.z")
    newest = max((t for t in tags if numbers(t[1:])), key=lambda t: numbers(t[1:]), default=None)
    if newest and numbers(version) <= numbers(newest[1:]):
        raise NotReady(f"{tag} is not newer than {newest}. Raise version in pyproject.toml")
    if next(p["version"] for p in tomllib.loads(lock)["package"] if p["name"] == "giffy") != version:
        raise NotReady("uv.lock has another giffy version. Run uv lock")
    installs = re.findall(r"github\.com/chrxsluu/giffy(?:\.git)?@([^\s\"'`]+)", readme)
    if set(installs) != {tag}:
        raise NotReady(f"README.md must install giffy@{tag}, found {', '.join(installs) or 'no install command'}")
    notes = changelog_section(changelog, version)
    if not notes:
        raise NotReady(f"CHANGELOG.md has no section for {version}")
    untyped = [line for line in notes if not re.match(rf"- ({'|'.join(TYPES)}): ", line)]
    if untyped:
        raise NotReady(f"CHANGELOG.md lines must start with {', '.join(f'{t}:' for t in TYPES)}. Fix: {untyped[0]}")
    return tag, "\n".join(notes)


if __name__ == "__main__":
    root = Path(__file__).parent.parent
    files = [(root / name).read_text() for name in ("pyproject.toml", "uv.lock", "README.md", "CHANGELOG.md")]
    try:
        tag, notes = check(*files, tags=re.findall(r"refs/tags/(\S+)$", sys.stdin.read(), re.M))
    except NotReady as reason:
        sys.exit(f"::error::{reason}")
    print(f"tag={tag}\nnotes<<END_OF_NOTES\n{notes}\nEND_OF_NOTES")
