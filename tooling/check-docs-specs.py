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
  `plan QC`, `iteration integration`, `iteration draft|drafts|package|packages|compass`,
  `plan artifacts`, `Draft overlay`, `future plan|plans|iteration|iterations`,
  `next iteration|iterations`. The Index section is scanned too; the rule
  declarations above it are not.
- **Listed in the index** (change obligation "Adding a page … add it to the
  index"): every page is linked from `docs/specs/README.md`, and every
  relative link in the index resolves to an existing Markdown page under
  `docs/specs/` — a link that leaves the corpus or names a non-page file is
  a violation.
- **No retired modules in the architecture tree**: the fenced crate tree whose
  first line is `crates/nexus-agent-host/` (with `Cargo.toml` and `└── src/`
  children) must not name the removed `capability/risk.rs` or
  `policy/permission.rs`; other code blocks and prose may record their
  retirement.
- **No retired host session persistence in any corpus page** (invariant
  "Retired host session persistence is not current state"): `sessions.json`
  and `nexus-acp-host::SessionManager` are refused in every line, including
  code fences. Only the live `apps/web/src/locales/en/sessions.json` and
  `apps/web/src/locales/zh-CN/sessions.json` paths are exempt. The index
  README is excluded because it declares the rule; retirement history belongs
  in `.agents/adr/`.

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

FILENAME_BAD = re.compile(r"(?:^|[-_.])(v\d+|20\d{2}-\d{2}-\d{2}|[iI]-\d{6})(?:[-_.]|$)")
VERSION_SIBLING = re.compile(r"-v\d+\.md$")
PLAN_TEXT = [
    re.compile(r"\bPR\s*\[?#\d+", re.IGNORECASE),
    re.compile(r"github\.com/42ch-dev/nexus/pull/\d+"),
    re.compile(r"post-merge\s+`?[0-9a-f]{7,}`?(?![\w`])", re.IGNORECASE),
    re.compile(r"(?<![\w])\.mstar/"),
    re.compile(r"(?<![\w-])[iI]-\d{6}(?![\w-])"),
    re.compile(r"(?<![\w-])v\d{4}-[a-z][a-z0-9-]*\b"),
    re.compile(r"\bP\d+-T\d+\b"),
    re.compile(r"\biteration\s+(?:drafts?|packages?|compass)\b", re.IGNORECASE),
    re.compile(r"\bpending\s+plan\b", re.IGNORECASE),
    re.compile(r"\bplan\s+QC\b", re.IGNORECASE),
    re.compile(r"\biteration\s+integration\b", re.IGNORECASE),
    re.compile(r"\bplan\s+artifacts\b", re.IGNORECASE),
    re.compile(r"\bDraft\s+overlay\b", re.IGNORECASE),
    re.compile(r"\bfuture\s+(?:plan|iteration)s?\b", re.IGNORECASE),
    re.compile(r"\bnext\s+iterations?\b", re.IGNORECASE),
]
HEADING = re.compile(r"^##\s+(.+?)\s*$", re.MULTILINE)
BLOCK_HEADING = re.compile(r"^ {0,3}#{1,6}(?:\s|$)")

# Retired modules must not reappear in the agent-host architecture tree. Only a
# fenced tree rooted at this path (first line, with `Cargo.toml` and `└── src/`
# children) is scanned; other code blocks and prose may mention retired paths.
ARCHITECTURE_MAP_MARKER = "crates/nexus-agent-host/"
RETIRED_MODULES = ("risk.rs", "permission.rs")
RETIRED_SESSION_NAMES = ("sessions.json", "nexus-acp-host::SessionManager")
LIVE_LOCALE_SESSION_PATHS = (
    "apps/web/src/locales/en/sessions.json",
    "apps/web/src/locales/zh-CN/sessions.json",
)

# (line, expected to match) — one positive case per PLAN_TEXT rule proves
# every rule fires, and the allowed vocabulary stays allowed.
PATTERN_CASES = [
    ("Origin: I-000064", True),
    ("plan v1220-harness-profile promoted", True),
    ("Task P4-T1 closes the gap", True),
    ("merge PR #12", True),
    ("see .mstar/plans/x.md", True),
    ("deferred until a pending plan lands", True),
    ("receipts await plan QC", True),
    ("see github.com/42ch-dev/nexus/pull/12", True),
    ("post-merge abcdef1 landed", True),
    ("notes from the iteration draft", True),
    ("the iteration package moved", True),
    ("iteration compass holds the plan", True),
    ("receipts await iteration integration", True),
    ("the plan artifacts stay local", True),
    ("a Draft overlay carried it", True),
    ("a future plan follows", True),
    ("a future iteration follows", True),
    ("future iterations may add it", True),
    ("future\niterations may add it", True),
    ("deferred until a pending\nplan lands", True),
    ("notes from the iteration\ndraft", True),
    ("two future plans follow", True),
    ("iteration drafts moved", True),
    ("iteration packages moved", True),
    ("next iteration work", True),
    ("next iterations work", True),
    ("tests/v179_dr67_acceptance.rs", False),
    ("## Design iteration logs", False),
    ("`grill-me` is the product entry", False),
    ("Grill #19 domain revision", False),
    ("The daemon serves chapter content over the local API.", False),
]

FILENAME_CASES = [
    ("I-000644-notes", True),
    ("v1220-harness-profile", True),
    ("2026-12-06-page", True),
    ("agent-host", False),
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
| [`angle.md`](<angle.md>) | Existing angle page |
| [`ref.md`][ref] | Existing full reference page |
| [collapsedpage][] | Existing collapsed reference page |
| [shortcutpage] | Existing shortcut reference page |
| [Old spec][OLD   SPEC] | Normalized full reference page |
| [old   spec] | Normalized shortcut reference page |
| [`gone.md`][gone] | Broken full reference page |
| [brokencollapsed][] | Broken collapsed reference page |
| [brokenshortcut] | Broken shortcut reference page |
| [Broken ref][broken ref] | Broken normalized reference page |
| [plain bracket text] | Ordinary bracketed text, not a link |
| [`gone-angle.md`](<gone-angle.md>) | Broken angle page |
| [`leak.md`](leak.md#section) | `I-000064` origin |
| [`leak2.md`](leak2.md) | `I-000065` second origin |
| [`missing.md`](missing.md) | Missing |
| [`outside.md`](../outside.md) | Outside the corpus |
| [`notes.txt`](notes.txt) | Not a page |
| [`site`](https://example.com/spec) | External |
| [`mail`](mailto:specs@example.com) | Mail |
| [`MAIL`](MAILTO:SPECS@EXAMPLE.COM) | Upper-case mail |
| [`anchor`](#agents) | Anchor |
| [`self`](<>) | Empty angle target |

[ref]: ref.md
[gone]: gone.md
[collapsedpage]: collapsed.md
[brokencollapsed]: gone-collapsed.md
[shortcutpage]: shortcut.md
[brokenshortcut]: gone-shortcut.md
[old   spec]: ref.md
[broken   ref]: gone-normalized.md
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


def plan_text_hits(text: str) -> bool:
    return any(pat.search(text) for pat in PLAN_TEXT)


def paragraphs(lines: list[tuple[int, str]]) -> list[tuple[int, str]]:
    """Group lines into blank-line-separated paragraphs.

    Returns `(start_line, joined_text)` so a phrase wrapped across source lines
    is evaluated as one block; callers map each match back to its actual line
    using the newlines before the match offset.
    """
    out: list[tuple[int, str]] = []
    block: list[str] = []
    start = 0
    for lineno, line in lines:
        if BLOCK_HEADING.match(line):
            if block:
                out.append((start, "\n".join(block)))
                block = []
            out.append((lineno, line))
            continue
        if line.strip():
            if not block:
                start = lineno
            block.append(line)
        elif block:
            out.append((start, "\n".join(block)))
            block = []
    if block:
        out.append((start, "\n".join(block)))
    return out


def plan_text_violations(label: str, lines: list[tuple[int, str]]) -> list[str]:
    out: list[str] = []
    for start, text in paragraphs(lines):
        hits: dict[int, str] = {}
        for pat in PLAN_TEXT:
            for match in pat.finditer(text):
                lineno = start + text.count("\n", 0, match.start())
                hits.setdefault(lineno, pat.pattern)
        for lineno in sorted(hits):
            out.append(f"{label}:{lineno}: plan text / merge reference: {hits[lineno]}")
    return out


def check_plan_text(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    lines = list(enumerate(text.splitlines(), 1))
    return plan_text_violations(rel(path), lines)


def retired_reference_violations(
    label: str, lines: list[tuple[int, str]], needles: tuple[str, ...]
) -> list[str]:
    return [
        f"{label}:{lineno}: retired module reference: {needle}"
        for lineno, line in lines
        for needle in needles
        if needle in line
    ]


def fenced_blocks(text: str) -> list[list[tuple[int, str]]]:
    """Lines inside each ``` fence, keeping 1-based file line numbers."""
    blocks: list[list[tuple[int, str]]] = []
    block: list[tuple[int, str]] = []
    inside = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith("```"):
            if inside:
                blocks.append(block)
                block = []
            inside = not inside
            continue
        if inside:
            block.append((lineno, line))
    if inside:
        blocks.append(block)
    return blocks


def is_architecture_tree(block: list[tuple[int, str]]) -> bool:
    """True only for the crate map: root line, `Cargo.toml` and a `src/` child."""
    content = [line.strip() for _, line in block if line.strip()]
    if not content or content[0] != ARCHITECTURE_MAP_MARKER:
        return False
    has_cargo = any(line.lstrip("├└│─ ").startswith("Cargo.toml") for line in content)
    has_src = any(line.startswith(("├── src/", "└── src/")) for line in content)
    return has_cargo and has_src


def architecture_map_lines(text: str) -> list[tuple[int, str]]:
    """Lines of every fenced block that is the `crates/nexus-agent-host/` tree."""
    return [
        line
        for block in fenced_blocks(text)
        if is_architecture_tree(block)
        for line in block
    ]


def check_retired_modules(path: Path) -> list[str]:
    lines = architecture_map_lines(path.read_text(encoding="utf-8"))
    return retired_reference_violations(rel(path), lines, RETIRED_MODULES)


def retired_session_contract_violations(label: str, text: str) -> list[str]:
    """Current-state prose must not revive the deleted ACP session cache."""
    violations = []
    for line_number, line in enumerate(text.splitlines(), 1):
        candidate = line
        for live_path in LIVE_LOCALE_SESSION_PATHS:
            candidate = candidate.replace(live_path, "")
        if any(name in candidate for name in RETIRED_SESSION_NAMES):
            violations.append(
                f"{label}:{line_number}: retired ACP session persistence contract"
            )
    return violations


def check_retired_session_contract(path: Path) -> list[str]:
    try:
        label = path.relative_to(ROOT).as_posix()
    except ValueError:
        label = path.as_posix()
    return retired_session_contract_violations(
        label, path.read_text(encoding="utf-8")
    )


def index_section(text: str) -> list[tuple[int, str]]:
    """The `## Index` section, 1-based line numbers, subsections included."""
    lines = text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.strip() == "## Index"), None)
    if start is None:
        return []
    end = next((j for j in range(start + 1, len(lines)) if HEADING.match(lines[j])), len(lines))
    return [(i + 1, lines[i]) for i in range(start + 1, end)]


LINK_INLINE = re.compile(r"\[[^\]]*\]\((?:<([^<>\n]+)>|([^)\s]+))")
LINK_REF = re.compile(r"\[([^\]]*)\]\[([^\]]*)\]")
LINK_SHORTCUT = re.compile(r"(?<!\])\[([^\[\]]+)\](?![\[(])")
REF_DEF = re.compile(r"^\s{0,3}\[([^\]]+)\]:\s*(?:<([^>]+)>|(\S+))", re.MULTILINE)


def ref_label(label: str) -> str:
    """Markdown reference label: trimmed, whitespace-collapsed, case-insensitive."""
    return " ".join(label.split()).casefold()


def reference_defs(text: str) -> dict[str, str]:
    """Reference-style link definitions (`[id]: target`) keyed by normalized label."""
    defs: dict[str, str] = {}
    for match in REF_DEF.finditer(text):
        defs.setdefault(ref_label(match.group(1)), match.group(2) or match.group(3))
    return defs


def line_link_targets(line: str, defs: dict[str, str]) -> list[str]:
    """Inline (`[x](path)`, `[x](<path>)`) and reference targets.

    Reference forms: full (`[x][id]`), collapsed (`[x][]`, label = text) and
    shortcut (`[x]`, label = text). A shortcut is a link only when its label has
    a definition, so ordinary bracketed prose is not treated as a link.
    """
    if REF_DEF.match(line):
        return []
    out = [match.group(1) or match.group(2) for match in LINK_INLINE.finditer(line)]
    for match in LINK_REF.finditer(line):
        target = defs.get(ref_label(match.group(2) or match.group(1)))
        if target:
            out.append(target)
    for match in LINK_SHORTCUT.finditer(line):
        target = defs.get(ref_label(match.group(1)))
        if target:
            out.append(target)
    normalized: list[str] = []
    for raw in out:
        target = raw.split("#", 1)[0]
        if target == "<>":
            continue
        normalized.append(target[2:] if target.startswith("./") else target)
    return normalized


def index_targets(index_text: str) -> set[str]:
    """Every link target in the index, normalized for comparison.

    Accepts inline targets (with or without `<...>` delimiters), reference-style
    links resolved through their definitions, `./path` and `path#anchor`, so a
    correct index row is not rejected for its spelling; the obligation is
    reachability.
    """
    defs = reference_defs(index_text)
    return {
        target
        for _, line in index_section(index_text)
        for target in line_link_targets(line, defs)
    }


def check_index(path: Path, targets: set[str]) -> list[str]:
    if path.relative_to(SPECS).as_posix() not in targets:
        return [f"{rel(path)}: not linked from docs/specs/README.md"]
    return []


def check_index_links(index_text: str, root: Path = SPECS, label: str | None = None) -> list[str]:
    """Every relative index link names an existing Markdown page under the root."""
    root = root.resolve()
    label = label or ("docs/specs/README.md" if root == SPECS.resolve() else "README")
    defs = reference_defs(index_text)
    out: list[str] = []
    for lineno, line in index_section(index_text):
        for target in line_link_targets(line, defs):
            if not target or "://" in target or target.lower().startswith("mailto:"):
                continue
            resolved = (root / target).resolve()
            try:
                resolved.relative_to(root)
            except ValueError:
                out.append(f"{label}:{lineno}: index link leaves the corpus: {target}")
                continue
            if resolved.suffix != ".md" or not resolved.is_file():
                out.append(f"{label}:{lineno}: index link is not an existing page: {target}")
    return out


def self_test() -> list[str]:
    out: list[str] = []
    for line, should_match in PATTERN_CASES:
        if plan_text_hits(line) != should_match:
            out.append(f"expected {'a match' if should_match else 'no match'} for: {line}")
    for name, should_match in FILENAME_CASES:
        if bool(FILENAME_BAD.search(name)) != should_match:
            out.append(f"expected filename {'rejected' if should_match else 'accepted'}: {name}")
    fenced = (
        "```text\n"
        "crates/nexus-agent-host/\n"
        "├── Cargo.toml\n"
        "└── src/\n"
        "    ├── capability/\n"
        "    │   └── risk.rs\n"
        "```\n"
        "The retired `capability/risk.rs` note stays outside the map.\n"
    )
    map_hits = retired_reference_violations(
        "F", architecture_map_lines(fenced), RETIRED_MODULES
    )
    if map_hits != ["F:6: retired module reference: risk.rs"]:
        out.append(f"fenced tree guard expected one in-tree hit, got: {map_hits}")
    map_linenos = {lineno for lineno, _ in architecture_map_lines(fenced)}
    if map_linenos != {2, 3, 4, 5, 6}:
        out.append(
            f"fenced tree guard must scan only the tree fence, got lines: {sorted(map_linenos)}"
        )
    code_block = (
        "```bash\n"
        "sed -n '1,20p' crates/nexus-agent-host/src/capability/risk.rs\n"
        "```\n"
    )
    code_hits = retired_reference_violations(
        "C", architecture_map_lines(code_block), RETIRED_MODULES
    )
    if code_hits:
        out.append(f"an ordinary code block must not be scanned, got: {code_hits}")
    session_hits = retired_session_contract_violations(
        "S",
        "Live sessions are in memory.\n"
        "{NEXUS_HOME}/agent-host/sessions.json\n"
        "`nexus-acp-host::SessionManager`\n",
    )
    if session_hits != [
        "S:2: retired ACP session persistence contract",
        "S:3: retired ACP session persistence contract",
    ]:
        out.append(f"retired session contract guard missed a revival: {session_hits}")
    if retired_session_contract_violations("S", "`HostManager` owns live sessions.\n"):
        out.append("retired session contract guard rejected current HostManager ownership")
    if retired_session_contract_violations(
        "S", "`apps/web/src/locales/en/sessions.json` and `apps/web/src/locales/zh-CN/sessions.json`\n"
    ):
        out.append("retired session contract guard rejected the live web locale path")
    bare_hits = retired_session_contract_violations(
        "S",
        "{NEXUS_HOME}/sessions.json\n"
        "crates/nexus-acp-host/sessions.json\n"
        "The host persists its session cache in `sessions.json`.\n"
        "`apps/web/src/locales/en/sessions.json` and `{NEXUS_HOME}/sessions.json`\n",
    )
    if [hit.split(":", 2)[1] for hit in bare_hits] != ["1", "2", "3", "4"]:
        out.append(f"retired session contract guard missed a bare or mixed revival: {bare_hits}")
    index_lines = index_section(SELF_TEST_README)
    first_row = next(lineno for lineno, line in index_lines if "`I-000064`" in line)
    second_row = next(lineno for lineno, line in index_lines if "`I-000065`" in line)
    plan_hits = plan_text_violations("README", index_lines)
    expected_rows = {first_row, second_row}
    found_rows = {int(hit.split(":", 2)[1]) for hit in plan_hits}
    if len(plan_hits) != 2 or found_rows != expected_rows or first_row == second_row:
        out.append(f"each marked index row must be reported on its own line, got: {plan_hits}")
    wrapped = plan_text_violations("W", [(5, "Lead-in line"), (6, "future"), (7, "iterations may add")])
    if len(wrapped) != 1 or not wrapped[0].startswith("W:6:"):
        out.append(f"a wrapped phrase must report its match line, got: {wrapped}")
    for heading in ("## future", "### future", "###### future"):
        heading_bound = plan_text_violations("H", [(1, heading), (2, "iterations may add")])
        if heading_bound:
            out.append(f"a heading must not join the following paragraph ({heading}): {heading_bound}")
    blank_bound = plan_text_violations("B", [(1, "future"), (2, ""), (3, "iterations may add")])
    if blank_bound:
        out.append(f"a blank line must separate paragraphs, got: {blank_bound}")
    with tempfile.TemporaryDirectory() as tmp:
        session_root = Path(tmp) / "docs" / "specs" / "agents"
        session_root.mkdir(parents=True)
        session_page = session_root / "acp-client-tech-spec.md"
        session_page.write_text(
            "# ACP\n\n## Scope\n\n"
            "{NEXUS_HOME}/agent-host/sessions.json\n",
            encoding="utf-8",
        )
        if check_retired_session_contract(session_page) != [
            f"{session_page.as_posix()}:5: retired ACP session persistence contract"
        ]:
            out.append("retired session guard must run on a differently named corpus page")
        session_page.write_text("# ACP\n\n`HostManager` owns live sessions.\n", encoding="utf-8")
        if check_retired_session_contract(session_page):
            out.append("retired session guard rejected current HostManager ownership")
        root = Path(tmp)
        (root / "page.md").write_text("# Page\n", encoding="utf-8")
        (root / "angle.md").write_text("# Angle\n", encoding="utf-8")
        (root / "ref.md").write_text("# Ref\n", encoding="utf-8")
        (root / "collapsed.md").write_text("# Collapsed\n", encoding="utf-8")
        (root / "shortcut.md").write_text("# Shortcut\n", encoding="utf-8")
        (root / "leak.md").write_text("# Leak\n", encoding="utf-8")
        (root / "leak2.md").write_text("# Leak 2\n", encoding="utf-8")
        (root / "notes.txt").write_text("notes\n", encoding="utf-8")
        links = check_index_links(SELF_TEST_README, root=root, label="README")
    expected = {
            "missing.md",
            "../outside.md",
            "notes.txt",
            "gone.md",
            "gone-angle.md",
            "gone-collapsed.md",
            "gone-shortcut.md",
            "gone-normalized.md",
        }
    if len(links) != len(expected) or any(not any(raw in link for link in links) for raw in expected):
        out.append(f"index link validation expected {sorted(expected)}, got: {links}")
    if any("<>" in link for link in links):
        out.append(f"an empty angle target must be skipped, got: {links}")
    if any("MAILTO" in link.upper() for link in links):
        out.append(f"a mail target must be exempt regardless of case, got: {links}")
    valid = {"page.md", "angle.md", "ref.md", "collapsed.md", "shortcut.md", "leak.md"}
    rejected = [link for link in links if link.rsplit(": ", 1)[-1] in valid]
    if rejected:
        out.append(f"index link validation rejected an existing page: {rejected}")
    targets = index_targets(SELF_TEST_README)
    for page in ("page.md", "angle.md", "ref.md", "collapsed.md", "shortcut.md"):
        if page not in targets:
            out.append(f"index target collection dropped a linked page: {page}")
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
        violations += check_retired_modules(page)
        violations += check_retired_session_contract(page)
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
