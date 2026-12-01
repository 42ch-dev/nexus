#!/usr/bin/env python3
"""Specs-corpus guard for `docs/specs/`.

Enforces only the rules `docs/specs/README.md` already declares, and nothing
more — a general Markdown linter belongs elsewhere:

- **Five sections, in order** per page: `Scope`, `Current state`,
  `Invariants`, `Where it lives`, `Change obligations`.
- **No version, date or iteration identifier in a filename** (invariant
  "Updated in place, no version suffixes"), and no `-vN` sibling of a page.
- **No plan text** (invariant "No plan text"): no merge/PR references
  (`PR #12`, `PR [#12]`, a `github.com/.../pull/12` URL, `post-merge <sha>`),
  no harness-internal `.mstar/` paths, no `i-NNNNNN` iteration ids.
- **Listed in the index**: every page is linked from `docs/specs/README.md`
  (change obligation "Adding a page … add it to the index").

Not checked: the "disjoint layers" and "registry is the catalog" invariants —
the first is judgement about content, the second is explicitly local-only.

Exit 0 when clean; 1 with one line per violation.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPECS = ROOT / "docs" / "specs"
INDEX = SPECS / "README.md"

SECTIONS = ["Scope", "Current state", "Invariants", "Where it lives", "Change obligations"]

FILENAME_BAD = re.compile(r"(?:^|[-_.])(v\d+|20\d{2}-\d{2}-\d{2}|i-\d{6})(?:[-_.]|$)")
VERSION_SIBLING = re.compile(r"-v\d+\.md$")
PLAN_TEXT = [
    re.compile(r"\bPR\s*\[?#\d+", re.IGNORECASE),
    re.compile(r"github\.com/42ch-dev/nexus/pull/\d+"),
    re.compile(r"post-merge\s+`[0-9a-f]{7,}`", re.IGNORECASE),
    re.compile(r"(?<![\w/])\.mstar/"),
    re.compile(r"(?<![\w-])i-\d{6}(?![\w-])"),
]
HEADING = re.compile(r"^##\s+(.+?)\s*$", re.MULTILINE)


def pages() -> list[Path]:
    index = INDEX.resolve()
    return sorted(p for p in SPECS.rglob("*.md") if p.resolve() != index)


def check_sections(path: Path) -> list[str]:
    heads = [m.group(1).strip() for m in HEADING.finditer(path.read_text(encoding="utf-8"))]
    present = [s for s in SECTIONS if s in heads]
    out: list[str] = []
    missing = [s for s in SECTIONS if s not in heads]
    if missing:
        out.append(f"{rel(path)}: missing section(s): {', '.join(missing)}")
        return out
    order = [heads.index(s) for s in SECTIONS]
    if order != sorted(order):
        got = [h for h in heads if h in SECTIONS]
        out.append(f"{rel(path)}: sections out of order: {' -> '.join(got)}")
    return out


def check_name(path: Path) -> list[str]:
    out: list[str] = []
    if FILENAME_BAD.search(path.stem):
        out.append(f"{rel(path)}: filename carries a version, date or iteration id")
    if VERSION_SIBLING.search(path.name):
        out.append(f"{rel(path)}: versioned sibling instead of an in-place update")
    return out


def check_plan_text(path: Path) -> list[str]:
    out: list[str] = []
    for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        for pat in PLAN_TEXT:
            if pat.search(line):
                out.append(f"{rel(path)}:{lineno}: plan text / merge reference: {pat.pattern}")
                break
    return out


LINK = re.compile(r"\]\(([^)\s]+)")


def index_targets(index_text: str) -> set[str]:
    """Every link target in the index, normalized for comparison.

    Accepts `path`, `./path` and `path#anchor`, so a correct index row is not
    rejected for its spelling; the obligation is reachability, not one form.
    """
    out: set[str] = set()
    for raw in LINK.findall(index_text):
        target = raw.split("#", 1)[0]
        if target.startswith("./"):
            target = target[2:]
        out.add(target)
    return out


def check_index(path: Path, targets: set[str]) -> list[str]:
    if path.relative_to(SPECS).as_posix() not in targets:
        return [f"{rel(path)}: not linked from docs/specs/README.md"]
    return []


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def main() -> int:
    if not INDEX.is_file():
        print(f"FAIL: {rel(INDEX)} is missing", file=sys.stderr)
        return 1
    targets = index_targets(INDEX.read_text(encoding="utf-8"))
    violations: list[str] = []
    for page in pages():
        violations += check_name(page)
        violations += check_sections(page)
        violations += check_plan_text(page)
        violations += check_index(page, targets)
    if violations:
        print("docs/specs corpus guard failed:", file=sys.stderr)
        for v in violations:
            print(f"  {v}", file=sys.stderr)
        return 1
    print(f"docs/specs corpus guard: {len(pages())} pages clean")
    return 0


if __name__ == "__main__":
    sys.exit(main())
