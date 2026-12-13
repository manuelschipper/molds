#!/usr/bin/env python3
"""Check a local release before tagging it: the tag names the workspace version,
and CHANGELOG.md has a dated, non-empty section for that version."""

import argparse
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def release_version():
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    return manifest["workspace"]["package"]["version"]


def check_changelog_section(version):
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    # Released sections are headed "## molds 0.4.2 — Dec 13, 2026".
    heading = re.compile(
        rf"^## molds {re.escape(version)} — [A-Z][a-z]{{2}} \d{{1,2}}, \d{{4}}\s*$",
        re.MULTILINE,
    )
    match = heading.search(changelog)
    if match is None:
        raise RuntimeError(
            f"CHANGELOG.md is missing a dated release heading for {version}"
        )
    boundary = re.search(r"^## ", changelog[match.end() :], re.MULTILINE)
    end = match.end() + boundary.start() if boundary else len(changelog)
    notes = changelog[match.end() : end].strip()
    if not notes:
        raise RuntimeError(f"CHANGELOG.md has no release notes for {version}")
    return notes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="Release tag, for example v0.4.2")
    parser.add_argument(
        "--notes-out",
        type=Path,
        help="Write the matched release notes section to this path",
    )
    args = parser.parse_args()

    version = release_version()
    expected_tag = f"v{version}"
    if args.tag != expected_tag:
        raise RuntimeError(
            f"release tag {args.tag!r} does not match package version; "
            f"expected {expected_tag!r}"
        )
    notes = check_changelog_section(version)
    if args.notes_out is not None:
        args.notes_out.write_text(notes + "\n", encoding="utf-8")
    print(f"Release metadata verified for molds {version}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, RuntimeError, tomllib.TOMLDecodeError) as error:
        print(f"check_release.py: {error}", file=sys.stderr)
        raise SystemExit(1)
