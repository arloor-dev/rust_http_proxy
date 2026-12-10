#!/usr/bin/env python3
"""Print [workspace.package].version, the repo's single SemVer source of truth."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

WORKSPACE_ROOT = Path(__file__).resolve().parents[1]


def read_workspace_version(root: Path = WORKSPACE_ROOT) -> str:
    cargo = root / "Cargo.toml"
    text = cargo.read_text()
    section = re.search(r"(?ms)^\[workspace\.package\]\s*\n(.*?)(?=^\[|\Z)", text)
    if section is None:
        raise ValueError(f"missing [workspace.package] in {cargo}")
    match = re.search(r'^version\s*=\s*"([^"]+)"', section.group(1), re.MULTILINE)
    if match is None:
        raise ValueError(f"missing version in [workspace.package] of {cargo}")
    return match.group(1)


def uses_workspace_version(crate_toml: Path) -> bool:
    text = crate_toml.read_text()
    section = re.search(r"(?ms)^\[package\]\s*\n(.*?)(?=^\[|\Z)", text)
    body = section.group(1) if section else ""
    return bool(re.search(r"^version\.workspace\s*=\s*true\b", body, re.MULTILINE))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "root",
        nargs="?",
        default=str(WORKSPACE_ROOT),
        help="workspace root containing Cargo.toml",
    )
    parser.add_argument(
        "--check-crate",
        action="append",
        default=[],
        help="crate Cargo.toml that must set version.workspace = true (repeatable)",
    )
    args = parser.parse_args()
    root = Path(args.root).resolve()
    try:
        version = read_workspace_version(root)
    except ValueError as exc:
        print(exc, file=sys.stderr)
        return 1
    for crate in args.check_crate:
        path = Path(crate)
        if not path.is_absolute():
            path = root / path
        if not uses_workspace_version(path):
            print(f"{path} must use version.workspace = true", file=sys.stderr)
            return 1
    print(version)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
