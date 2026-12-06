#!/usr/bin/env python3
"""Specs-corpus guard for `docs/specs/`.

Enforces only the rules `docs/specs/README.md` already declares, and nothing
more — a general Markdown linter belongs elsewhere:

- **Five sections, in order** per page: `Scope`, `Current state`,
  `Invariants`, `Where it lives`, `Change obligations`.
- **No version, date or iteration identifier in a filename** (invariant
  "Updated in place, no version suffixes"), and no `-vN` sibling of a page.
- **No plan text** (invariant "No plan text"): no issue ids (`I-000064`),
  plan slugs (`v1220-harness-profile`), plan task ids (`P4-T1`), merge/PR
  references (`PR #12`, a `github.com/.../pull/12` URL, `post-merge <sha>`),
  harness-internal `.mstar/` paths, or process phrases — `pending plan`,
  `plan QC`, `iteration integration`, `iteration draft|package|compass`,
  `plan artifacts`, `Draft overlay`, `future plan|iteration`,
  `next iteration`. The Index section is scanned too; the rule declarations
  above it are not.
- **Listed in the index** (change obligation "Adding a page … add it to the
  index"): every page is linked from `docs/specs/README.md`, and every
  relative link in the index resolves to an existing Markdown page under
  `docs/specs/` — a link that leaves the corpus or names a non-page file is
  a violation.

Not checked: the "disjoint layers" and "registry is the catalog" invariants —
the first is judgement about content, the second is explicitly local-only.

The self-test runs before the corpus scan, so CI needs no extra command.
Exit 0 when clean; 1 with one line per violation.
"""

from __future__ import annotations

import re
import sys
import tempfile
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
    re.compile(r"post-merge\s+`?[0-9a-f]{7,}`?(?![\w`])", re.IGNORECASE),
    re.compile(r"(?<![\w])\.mstar/"),
    re.compile(r"(?<![\w-])[iI]-\d{6}(?![\w-])"),
    re.compile(r"(?<![\w-])v\d{4}-[a-z][a-z0-9-]*\b"),
    re.compile(r"\bP\d+-T\d+\b"),
    re.compile(r"\biteration\s+(?:draft|package|compass)\b", re.IGNORECASE),
    re.compile(r"\bpending\s+plan\b", re.IGNORECASE),
    re.compile(r"\bplan\s+QC\b", re.IGNORECASE),
    re.compile(r"\biteration\s+integration\b", re.IGNORECASE),
    re.compile(r"\bplan\s+artifacts\b", re.IGNORECASE),
    re.compile(r"\bDraft\s+overlay\b", re.IGNORECASE),
    re.compile(r"\bfuture\s+(?:plan|iteration)\b", re.IGNORECASE),
    re.compile(r"\bnext\s+iteration\b", re.IGNORECASE),
]
HEADING = re.compile(r"^##\s+(.+?)\s*$", re.MULTILINE)

# (line, expected to match) — proves every rule fires and the allowed
# vocabulary stays allowed.
PATTERN_CASES = [
    ("Origin: I-000064", True),
    ("plan v1220-harness-profile promoted", True),
    ("Task P4-T1 closes the gap", True),
    ("merge PR #12", True),
    ("see .mstar/plans/x.md", True),
    ("deferred until a pending plan lands", True),
    ("receipts await plan QC", True),
    ("tests/v179_dr67_acceptance.rs", False),
    ("## Design iteration logs", False),
    ("`grill-me` is the product entry", False),
    ("Grill #19 domain revision", False),
    ("The daemon serves chapter content over the local API.", False),
]

# The rule declarations above the Index name every prohibited marker; they
# must not be scanned as index text, while the marked index row must be.
SELF_TEST_README = """\
# Corpus

## Invariants

- **No plan text.** No `I-000064`, plan slug `v1220-harness-profile`, task
  `P4-T1`, `.mstar/` path, `pending plan`, `plan QC`, `next iteration`, or
  `Draft overlay` in a page.

## Index

| [`page.md`](page.md) | Existing page |
| [`leak.md`](leak.md#section) | `I-000064` origin |
| [`missing.md`](missing.md) | Missing |
| [`outside.md`](../outside.md) | Outside the corpus |
| [`notes.txt`](notes.txt) | Not a page |
| [`site`](https://example.com/spec) | External |
| [`mail`](mailto:specs@example.com) | Mail |
| [`anchor`](#agents) | Anchor |
"""


def pages() -> list[Path]:
    index = INDEX.resolve()
    return sorted(p for p in SPECS.rglob("*.md") if p.resolve() != index)


def check_sections(path: Path) -> list[str]:
    heads = [m.group(1).strip() for m in HEADING.finditer(path.read_text(encoding="utf-8"))]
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


def plan_text_hits(line: str) -> bool:
    return any(pat.search(line) for pat in PLAN_TEXT)


def plan_text_violations(label: str, lines: list[tuple[int, str]]) -> list[str]:
    out: list[str] = []
    for lineno, line in lines:
        for pat in PLAN_TEXT:
            if pat.search(line):
                out.append(f"{label}:{lineno}: plan text / merge reference: {pat.pattern}")
                break
    return out


def check_plan_text(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    lines = list(enumerate(text.splitlines(), 1))
    return plan_text_violations(rel(path), lines)


def index_section(text: str) -> list[tuple[int, str]]:
    """The `## Index` section, 1-based line numbers, subsections included."""
    lines = text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.strip() == "## Index"), None)
    if start is None:
        return []
    end = next((j for j in range(start + 1, len(lines)) if HEADING.match(lines[j])), len(lines))
    return [(i + 1, lines[i]) for i in range(start + 1, end)]


LINK = re.compile(r"\]\(([^)\s]+)")


def link_target(raw: str) -> str:
    target = raw.split("#", 1)[0]
    return target[2:] if target.startswith("./") else target


def index_targets(index_text: str) -> set[str]:
    """Every link target in the index, normalized for comparison.

    Accepts `path`, `./path` and `path#anchor`, so a correct index row is not
    rejected for its spelling; the obligation is reachability, not one form.
    """
    return {link_target(raw) for _, line in index_section(index_text) for raw in LINK.findall(line)}


def check_index(path: Path, targets: set[str]) -> list[str]:
    if path.relative_to(SPECS).as_posix() not in targets:
        return [f"{rel(path)}: not linked from docs/specs/README.md"]
    return []


def check_index_links(index_text: str, root: Path = SPECS, label: str | None = None) -> list[str]:
    """Every relative index link names an existing Markdown page under the root."""
    root = root.resolve()
    label = label or ("docs/specs/README.md" if root == SPECS.resolve() else "README")
    out: list[str] = []
    for lineno, line in index_section(index_text):
        for raw in LINK.findall(line):
            target = link_target(raw)
            if not target or "://" in target or target.startswith(("mailto:", "#")):
                continue
            resolved = (root / target).resolve()
            try:
                resolved.relative_to(root)
            except ValueError:
                out.append(f"{label}:{lineno}: index link leaves the corpus: {raw}")
                continue
            if resolved.suffix != ".md" or not resolved.is_file():
                out.append(f"{label}:{lineno}: index link is not an existing page: {raw}")
    return out


def self_test() -> list[str]:
    out: list[str] = []
    for line, should_match in PATTERN_CASES:
        if plan_text_hits(line) != should_match:
            out.append(f"expected {'a match' if should_match else 'no match'} for: {line}")
    index_lines = index_section(SELF_TEST_README)
    marked_line = next((lineno for lineno, line in index_lines if "`I-000064`" in line), None)
    plan_hits = plan_text_violations("README", index_lines)
    if len(plan_hits) != 1 or not plan_hits[0].startswith(f"README:{marked_line}:"):
        out.append(f"a marked index row must be the only plan-text hit, got: {plan_hits}")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "page.md").write_text("# Page\n", encoding="utf-8")
        (root / "leak.md").write_text("# Leak\n", encoding="utf-8")
        (root / "notes.txt").write_text("notes\n", encoding="utf-8")
        links = check_index_links(SELF_TEST_README, root=root, label="README")
    expected = {"missing.md", "../outside.md", "notes.txt"}
    if len(links) != len(expected) or any(not any(raw in link for link in links) for raw in expected):
        out.append(f"index link validation expected {sorted(expected)}, got: {links}")
    if any("page.md" in link for link in links):
        out.append("index link validation rejected an existing page")
    if "page.md" not in index_targets(SELF_TEST_README):
        out.append("index target collection dropped a linked page")
    return out


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def main() -> int:
    failures = self_test()
    if failures:
        print("docs/specs corpus guard self-test failed:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    if not INDEX.is_file():
        print(f"FAIL: {rel(INDEX)} is missing", file=sys.stderr)
        return 1
    index_text = INDEX.read_text(encoding="utf-8")
    targets = index_targets(index_text)
    violations: list[str] = []
    violations += plan_text_violations(rel(INDEX), index_section(index_text))
    violations += check_index_links(index_text)
    corpus = pages()
    for page in corpus:
        violations += check_name(page)
        violations += check_sections(page)
        violations += check_plan_text(page)
        violations += check_index(page, targets)
    if violations:
        print("docs/specs corpus guard failed:", file=sys.stderr)
        for v in violations:
            print(f"  {v}", file=sys.stderr)
        return 1
    print(f"docs/specs corpus guard: {len(corpus)} pages clean")
    return 0


if __name__ == "__main__":
    sys.exit(main())
