#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# check-sqlx-ownership.sh — SQL ownership guard (storage ownership D1–D3).
#
# Only `crates/nexus-local-db` may hold SQL. This guard scans tracked and
# untracked-not-ignored production Rust source under `crates/*/src/**/*.rs`
# and `apps/*/src/**/*.rs` for `sqlx::query` and its variants (`query_as`,
# `query_scalar`, `query_unchecked`, `!` macro and turbofish forms), single,
# grouped or renamed `use sqlx::query…` imports, `use sqlx as <alias>` crate
# aliases and `use sqlx::*` globs, including bare and alias-qualified calls.
# Existing out-of-owner sites are snapshotted in
# `tooling/sqlx-query-allowlist.tsv`:
#   path<TAB>symbol<TAB>expected_count<TAB>disposition
# The snapshot only shrinks; a new unmatched site, a stale row, a duplicate row
# or a count mismatch fails. Never a module, line-number or comment waiver.
#
# Classification: one lexer pass per file blanks comments (nested block
# comments included) and string/char/raw string contents; test-gated item
# bodies (`mod … { }`, macro bodies, `fn`/`impl`/`const`/`static`/`struct`/
# `enum`/… blocks, statement-level `{ … }` under `#[cfg(test)]`,
# `#[cfg(all(…, test))]`) and files declared by out-of-line
# `#[cfg(test)] mod <name>;` (plus plain `mod y;` children reached from them
# recursively) are excluded, and an unclassifiable test-gated
# opaque body (e.g. `include!(…)`) fails closed. `#[cfg(any(test, …))]`,
# `#[cfg(not(test))]` and field annotations stay scanned.
#
# Usage (from repository root):
#   bash tooling/check-sqlx-ownership.sh                    # scan the repo
#   bash tooling/check-sqlx-ownership.sh <path|file.rs>     # scan a fixture
#   bash tooling/check-sqlx-ownership.sh --print-allowlist  # snapshot maintenance only
# Fixture targets resolve allowlist paths against the fixture root: a directory
# argument uses itself, while a direct file or nested crate directory keeps the
# `crates/<crate>/src/...` or `apps/<crate>/src/...` prefix so owner-crate and
# allowlist keys match repository scans. In fixture mode the allowlist starts
# empty unless SQLX_OWNERSHIP_ALLOWLIST is set. SQLX_OWNERSHIP_ALLOWLIST
# overrides the allowlist path (the test harness scans a copied fixture file).
#
# Exit codes: 0 — no unexempted SQL site; 1 — violation / bad input.
# ---------------------------------------------------------------------------
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export ROOT
cd "$ROOT"

python3 - "$@" <<'PY'
import os
import re
import subprocess
import sys

root = os.environ["ROOT"]
allowlist_override = os.environ.get("SQLX_OWNERSHIP_ALLOWLIST") or ""
allowlist_path = allowlist_override or os.path.join(
    root, "tooling", "sqlx-query-allowlist.tsv"
)

SCAN_RE = re.compile(r"^(?:crates|apps)/[^/]+/src/.+\.rs$")
OWNER_PREFIX = "crates/nexus-local-db/"
SQLX_QUERY_RE = re.compile(r"(?<![A-Za-z0-9_])sqlx\s*::\s*query(?:_[a-z_]+)?\b")
USE_SQLX_QUERY_RE = re.compile(
    r"(?<![A-Za-z0-9_])use\s+(?:::)?sqlx\s*::\s*query(?:_[a-z_]+)?\b"
)
USE_KEYWORD_RE = re.compile(r"(?<![A-Za-z0-9_])use\s+")
QUERY_IMPORT_RE = re.compile(
    r"^(query(?:_[a-z_]+)?)(?:\s+as\s+([A-Za-z_]\w*))?$"
)
IDENT_RE = re.compile(r"^[A-Za-z_]\w*$")
DEFAULT_DISPOSITION = (
    "snapshot batch 1: existing SQL outside the owner, migrates in later batches"
)
CFG_ATTR_RE = re.compile(r"^\s*#\[cfg\((.*)\)\]")
RAW_STRING_RE = re.compile(r'b?r(#*)"')
MOD_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z_]\w*")
MOD_DECL_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;"
)
MACRO_BODY_RE = re.compile(r"^\s*(?:::)?(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*!\s*\{")
ITEM_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?"
    r"(?:(?:async|unsafe|default)\s+)*"
    r"(?:const|static|fn|use|struct|enum|impl|trait|type|extern|macro_rules!)\b"
)
BLOCK_RE = re.compile(r"^\s*\{")
OPAQUE_RE = re.compile(r"^\s*(?:::)?(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*!")
FN_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)")
ITEM_SYM_RE = re.compile(r"\b(?:const|static)\s+([A-Za-z_]\w*)")
IMPL_FOR_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?impl(?:\s*<[^>]*>)?\s+"
    r"[^{]*?\bfor\s+([A-Za-z_]\w*)"
)
IMPL_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?impl(?:\s*<[^>]*>)?\s+([A-Za-z_]\w*)"
)

errors = []


def fail(msg):
    errors.append(msg)


def load_allowlist():
    """(path, symbol) -> (expected_count, disposition, line_number)."""
    rows = {}
    if not os.path.isfile(allowlist_path):
        fail(f"allowlist missing: {allowlist_path}")
        return rows
    with open(allowlist_path, encoding="utf-8") as fh:
        for num, line in enumerate(fh, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) != 4 or not all(part.strip() for part in parts):
                fail(
                    f"{allowlist_path}:{num}: expected "
                    "path<TAB>symbol<TAB>count<TAB>disposition"
                )
                continue
            path, symbol, count_text, disposition = parts
            try:
                expected = int(count_text)
            except ValueError:
                fail(
                    f"{allowlist_path}:{num}: expected_count is not an integer: "
                    f"{count_text!r}"
                )
                continue
            if expected < 0:
                fail(
                    f"{allowlist_path}:{num}: expected_count must be non-negative: "
                    f"{count_text!r}"
                )
                continue
            key = (path, symbol)
            if key in rows:
                fail(
                    f"{allowlist_path}:{num}: duplicate allowlist row for "
                    f"{path} {symbol}"
                )
                continue
            rows[key] = (expected, disposition, num)
    return rows


def item_encloses(masked, header_line, idx):
    """True when the item starting on `header_line` has a body containing `idx`."""
    delim, open_line, open_col = next_body_delim(masked, header_line, 0)
    if delim != "brace" or open_line > idx:
        return False
    end = body_end(masked, open_line, open_col)
    return end is not None and end >= idx


def enclosing_symbol(masked, idx):
    """Enclosing `Impl::name` (or bare `name`) for the 0-based hit line, from code."""
    fn = item = impl = None
    for j in range(idx, -1, -1):
        line = masked[j]
        if fn is None:
            m = FN_RE.search(line)
            if m and item_encloses(masked, j, idx):
                fn = m.group(1)
        if item is None:
            m = ITEM_SYM_RE.search(line)
            if m and item_encloses(masked, j, idx):
                item = m.group(1)
        if impl is None:
            m = IMPL_FOR_RE.search(line) or IMPL_RE.search(line)
            if m and item_encloses(masked, j, idx):
                impl = m.group(1)
        if (fn or item) and impl:
            break
    name = fn or item
    if impl and name:
        return f"{impl}::{name}"
    return name or impl or "<unknown>"


def split_top_level(expr):
    """Comma-separated non-empty items of `expr` at paren/brace depth 0."""
    parts, depth, buf = [], 0, []
    for ch in expr:
        if depth == 0 and ch == ",":
            parts.append("".join(buf))
            buf = []
            continue
        if ch in "({":
            depth += 1
        elif ch in ")}":
            depth -= 1
        buf.append(ch)
    parts.append("".join(buf))
    # A trailing comma (`any(test,)`) or a stray comma leaves an empty part.
    return [part for part in parts if part.strip()]


def requires_test(expr):
    """True only when the predicate set holds *only* under test compilation.

    `test` and a conjunct of `all(..)` require it; `any(..)` requires it only
    when every disjunct does, so `any(test, feature = ..)` never counts.
    """
    parts = split_top_level(expr)
    if len(parts) > 1:
        # `cfg(a, b)` is not valid Rust; require test from every part.
        return all(requires_test(part) for part in parts)
    if not parts:
        return False
    m = re.match(r"\s*([A-Za-z_]\w*)\s*(?:\((.*)\))?\s*(=.*)?$", parts[0])
    if not m:
        return False
    name, inner, is_key = m.group(1), m.group(2), m.group(3)
    if is_key is not None:
        # `key = "value"` predicate (e.g. `feature = "test"`): never a gate.
        return False
    if inner is None:
        return name == "test"
    if name == "all":
        return any(requires_test(item) for item in split_top_level(inner))
    if name == "any":
        disjuncts = split_top_level(inner)
        # Empty `any()` never holds; otherwise every disjunct must require test.
        return bool(disjuncts) and all(requires_test(item) for item in disjuncts)
    return False


def test_gate_match(line):
    """The `#[cfg(..)]` match when the line compiles only under test, else None."""
    m = CFG_ATTR_RE.match(line)
    if not m or not requires_test(m.group(1)):
        return None
    return m


def char_literal_end(text, k):
    """Index just past a `'x'` / `'\\n'` char literal at `k`, else None.

    A lifetime (`'a`, as in `<'a>`) is not a char literal and matches nothing.
    """
    after = k + 1
    if after >= len(text):
        return None
    if text[after] == "\\":
        end = text.find("'", after + 2)
        return end + 1 if end >= 0 else None
    if text[after] != "'" and after + 1 < len(text) and text[after + 1] == "'":
        return after + 2
    return None


def literal_span(line, k):
    """`(end, carry)` for a literal opening at `k`, else None.

    `end` is just past the literal (or `len(line)` when it continues on the
    next line); `carry` is the lexer state the next line starts in.
    """
    raw = RAW_STRING_RE.match(line, k)
    if raw:
        closing = '"' + raw.group(1)
        end = line.find(closing, raw.end())
        if end < 0:
            return len(line), ("raw", raw.group(1))
        return end + len(closing), None
    if line.startswith('b"', k):
        k += 1
    if line[k] == '"':
        j = k + 1
        while j < len(line):
            if line[j] == "\\":
                j += 2
                continue
            if line[j] == '"':
                return j + 1, None
            j += 1
        return len(line), "string"
    if line[k] == "'":
        end = char_literal_end(line, k)
        if end is not None:
            return end, None
    return None


def code_mask(lines):
    """Per-line copies of `lines` with comments and literals blanked to spaces.

    One lexical pass per file, so a brace count sees only code. Nested block
    comments, plain strings and raw strings carry across lines; a lifetime
    stays code.
    """
    masked = []
    mode = None
    block_depth = 0
    for line in lines:
        out = list(line)
        k = 0
        while k < len(line):
            if mode == "block":
                if line.startswith("/*", k):
                    out[k:k + 2] = [" "] * 2
                    block_depth += 1
                    k += 2
                    continue
                if line.startswith("*/", k):
                    out[k:k + 2] = [" "] * 2
                    block_depth -= 1
                    if block_depth == 0:
                        mode = None
                    k += 2
                    continue
                out[k] = " "
                k += 1
                continue
            if mode == "string":
                if line[k] == "\\" and k + 1 < len(line):
                    out[k:k + 2] = [" "] * 2
                    k += 2
                    continue
                out[k] = " "
                if line[k] == '"':
                    mode = None
                k += 1
                continue
            if mode is not None:  # ("raw", hashes)
                closing = '"' + mode[1]
                if line.startswith(closing, k):
                    out[k:k + len(closing)] = [" "] * len(closing)
                    mode = None
                    k += len(closing)
                    continue
                out[k] = " "
                k += 1
                continue
            if line.startswith("//", k):
                out[k:] = [" "] * (len(line) - k)
                break
            if line.startswith("/*", k):
                out[k:k + 2] = [" "] * 2
                mode = "block"
                block_depth = 1
                k += 2
                continue
            span = literal_span(line, k)
            if span is not None:
                end, mode = span
                end = min(end, len(line))
                out[k:end] = [" "] * (end - k)
                k = end
                continue
            k += 1
        masked.append("".join(out))
    return masked


def body_open(masked, line, col):
    """First code `{` at or after `masked[line][col]` as `(line, col)`."""
    for idx in range(line, len(masked)):
        brace = masked[idx].find("{", col if idx == line else 0)
        if brace >= 0:
            return idx, brace
    return None, None


def body_end(masked, open_line, open_col):
    """Last line of the `{ … }` body opening at `masked[open_line][open_col]`."""
    depth = 0
    for idx in range(open_line, len(masked)):
        text = masked[idx]
        k = open_col if idx == open_line else 0
        while k < len(text):
            if text[k] == "{":
                depth += 1
            elif text[k] == "}":
                depth -= 1
                if depth == 0:
                    return idx
            k += 1
    return None


def next_body_delim(masked, line, col):
    """First code `{` or `;` at or after `masked[line][col]` as `(kind, line, col)`."""
    for idx in range(line, len(masked)):
        text = masked[idx]
        k = col if idx == line else 0
        while k < len(text):
            if text[k] == "{":
                return "brace", idx, k
            if text[k] == ";":
                return "semi", idx, k
            k += 1
    return None, None, None


def balanced_angle_end(text, open_idx):
    """Index just past the `>` closing the `<` at `open_idx`, else None."""
    depth = 0
    k = open_idx
    while k < len(text):
        ch = text[k]
        if ch == "<":
            depth += 1
        elif ch == ">" and not (k > open_idx and text[k - 1] == "-"):
            depth -= 1
            if depth == 0:
                return k + 1
        k += 1
    return None


def skip_space(text, k):
    while k < len(text) and text[k].isspace():
        k += 1
    return k


def call_site_at(text, end):
    """True when the path ending at `end` is called as a function or macro."""
    j = skip_space(text, end)
    if j < len(text) and text[j] == "!":
        j = skip_space(text, j + 1)
    if text.startswith("::", j):
        k = skip_space(text, j + 2)
        if k < len(text) and text[k] == "<":
            end = balanced_angle_end(text, k)
            if end is None:
                return True
            j = skip_space(text, end)
    return j < len(text) and text[j] == "("


def is_definition_at(text, start):
    """True when the identifier at `start` names an item, not a call."""
    return bool(
        re.search(
            r"\b(?:fn|struct|enum|union|type|const|static|macro_rules!)\s*$",
            text[:start],
        )
    )


def compact_use(item):
    """A `use` path with punctuation spacing normalized and runs collapsed."""
    text = re.sub(r"\s+", " ", item.strip())
    return re.sub(r"\s*([:{}*,])\s*", r"\1", text)


def add_use_item(part, bare_names, crate_aliases, state):
    if part == "*":
        state["glob"] = True
        return
    m = re.match(r"^self(?:\s+as\s+([A-Za-z_]\w*))?$", part)
    if m:
        if m.group(1):
            crate_aliases.add(m.group(1))
        return
    m = QUERY_IMPORT_RE.match(part)
    if m:
        bare_names.add(m.group(2) or m.group(1))
        state["query_import"] = True


def parse_sqlx_use(item, bare_names, crate_aliases, state):
    """Collect query symbols, crate aliases and globs from a `use` path."""
    path = compact_use(item).lstrip(":")
    if path.startswith("{") and path.endswith("}"):
        for part in split_top_level(path[1:-1]):
            parse_sqlx_use(part.strip(), bare_names, crate_aliases, state)
        return
    if path.startswith("sqlx "):
        alias = path[5:].strip()
        if alias.startswith("as ") and IDENT_RE.match(alias[3:].strip()):
            crate_aliases.add(alias[3:].strip())
        return
    if not path.startswith("sqlx::"):
        return
    rest = path[6:]
    if rest == "*":
        state["glob"] = True
    elif rest.startswith("{") and rest.endswith("}"):
        for part in split_top_level(rest[1:-1]):
            add_use_item(part.strip(), bare_names, crate_aliases, state)
    else:
        add_use_item(rest, bare_names, crate_aliases, state)


def collect_sqlx_imports(text, skip):
    """Bare query names, crate aliases, glob flag and import hit offsets."""
    bare_names = set()
    crate_aliases = set()
    import_starts = []
    glob_import = False
    for m in USE_KEYWORD_RE.finditer(text):
        if text.count("\n", 0, m.start()) in skip:
            continue
        semi = text.find(";", m.end())
        if semi < 0:
            break
        state = {"glob": False, "query_import": False}
        parse_sqlx_use(text[m.end():semi], bare_names, crate_aliases, state)
        glob_import = glob_import or state["glob"]
        if state["query_import"]:
            import_starts.append(m.start())
    return bare_names, crate_aliases, glob_import, import_starts


def query_hit_lines(masked, skip=()):
    """0-based line indexes for every distinct sqlx query call or import site."""
    text = "\n".join(masked)
    starts = set()
    for m in SQLX_QUERY_RE.finditer(text):
        if call_site_at(text, m.end()):
            starts.add(m.start())
    for m in USE_SQLX_QUERY_RE.finditer(text):
        starts.add(m.start())
    bare_names, crate_aliases, glob_import, import_starts = (
        collect_sqlx_imports(text, skip)
    )
    starts.update(import_starts)
    for alias in crate_aliases:
        pattern = re.compile(
            r"(?<![A-Za-z0-9_:])"
            + re.escape(alias)
            + r"\s*::\s*query(?:_[a-z_]+)?\b"
        )
        for m in pattern.finditer(text):
            if call_site_at(text, m.end()):
                starts.add(m.start())
    bare_patterns = []
    if glob_import:
        bare_patterns.append(r"query(?:_[a-z_]+)?")
    bare_patterns.extend(re.escape(name) for name in sorted(bare_names))
    if bare_patterns:
        pattern = re.compile(
            r"(?<![A-Za-z0-9_:.])(" + "|".join(bare_patterns) + r")\b"
        )
        for m in pattern.finditer(text):
            if is_definition_at(text, m.start()):
                continue
            if call_site_at(text, m.end()):
                starts.add(m.start())
    hits = []
    for pos in starts:
        line = text.count("\n", 0, pos)
        if line not in skip:
            hits.append(line)
    return sorted(hits)


def test_module_spans(rel, masked):
    """(line indexes to skip, out-of-line test `mod` names).

    Every decision reads the mask (gate, item kind, body braces); line numbers
    come from list indices, so masked and raw indices stay interchangeable.
    """
    skip = set()
    test_mods = []
    i = 0
    while i < len(masked):
        attr = test_gate_match(masked[i])
        if attr is None:
            i += 1
            continue
        # The gated item may start on the attribute's own line
        # (`#[cfg(test)] mod tests { }`).
        rest = masked[i][attr.end():]
        same_line = bool(rest.strip())
        if same_line:
            item_line = i
            item_col = attr.end() + (len(rest) - len(rest.lstrip()))
        else:
            item_line = i + 1
            while item_line < len(masked) and (
                not masked[item_line].strip()
                or masked[item_line].lstrip().startswith("#[")
            ):
                item_line += 1
            if item_line >= len(masked):
                fail(
                    f"{rel}:{i + 1}: test-gated attribute at EOF — "
                    "cannot classify the item"
                )
                i += 1
                continue
            item_col = 0
        item = masked[item_line][item_col:]
        mod_decl = MOD_DECL_RE.match(item)
        if mod_decl:
            # Out-of-line `mod tests;`: the body is the sibling file, which
            # the caller excludes from the production scan.
            test_mods.append(mod_decl.group(1))
            i += 1
            continue
        if MOD_RE.match(item):
            kind = "mod"
        elif MACRO_BODY_RE.match(item):
            kind = "macro"
        elif BLOCK_RE.match(item):
            # Statement-level `#[cfg(test)] { … }`: a balanced brace body the
            # tracker can delimit exactly.
            kind = "block"
        else:
            kind = None
        if kind is not None:
            # Both body kinds close at the matching brace in the masked code;
            # a body that opens and closes on one line is that one line.
            open_line, open_col = body_open(masked, item_line, item_col)
            if open_line is None:
                fail(f"{rel}:{i + 1}: test-gated {kind} without a body")
                i = item_line + 1
                continue
            end = body_end(masked, open_line, open_col)
            if end is None:
                fail(f"{rel}:{i + 1}: test-gated {kind} body is unbalanced")
                i = item_line + 1
                continue
            skip.update(range(i, end + 1))
            i = end + 1
            continue
        if ITEM_RE.match(item):
            delim, open_line, open_col = next_body_delim(
                masked, item_line, item_col
            )
            if delim == "brace":
                end = body_end(masked, open_line, open_col)
                if end is None:
                    fail(f"{rel}:{i + 1}: test-gated item body is unbalanced")
                    i = item_line + 1
                    continue
                skip.update(range(i, end + 1))
                i = end + 1
                continue
            # Semicolon-terminated item (`use`, unit `struct`, trait method
            # declaration): mask the attribute and item lines; production
            # below stays visible.
            if delim == "semi":
                skip.update(range(i, open_line + 1))
                i = open_line + 1
                continue
            i += 1
            continue
        if OPAQUE_RE.match(item):
            fail(
                f"{rel}:{i + 1}: test-gated attribute on an opaque body — "
                "cannot classify the item"
            )
            i += 1
            continue
        # A struct field, expression or statement cannot open a module span.
        i += 1
    return skip, test_mods


def module_file_candidates(declarer_path, name):
    """`(file, mod.rs)` candidates for `mod <name>;` declared in `declarer_path`."""
    directory = os.path.dirname(declarer_path)
    stem = os.path.splitext(os.path.basename(declarer_path))[0]
    if stem not in ("lib", "main", "mod"):
        directory = os.path.join(directory, stem)
    return (
        os.path.join(directory, name + ".rs"),
        os.path.join(directory, name, "mod.rs"),
    )


def cfg_state_under_test(expr):
    """True/False/None for whether `expr` holds under cfg(test), when knowable."""
    parts = split_top_level(expr)
    if len(parts) != 1:
        return None
    m = re.match(r"\s*([A-Za-z_]\w*)\s*(?:\((.*)\))?\s*(=.*)?$", parts[0])
    if not m:
        return None
    name, inner, is_key = m.group(1), m.group(2), m.group(3)
    if is_key is not None:
        return None
    if inner is None:
        return True if name == "test" else None
    if name == "not":
        state = cfg_state_under_test(inner)
        return None if state is None else not state
    if name == "all":
        states = [cfg_state_under_test(item) for item in split_top_level(inner)]
        if any(state is False for state in states):
            return False
        return True if states and all(state is True for state in states) else None
    if name == "any":
        states = [cfg_state_under_test(item) for item in split_top_level(inner)]
        if any(state is True for state in states):
            return True
        return False if states and all(state is False for state in states) else None
    return None


def plain_mod_decls(masked):
    """Names from plain out-of-line `mod y;` declarations active under test."""
    names = []
    cfgs = []
    for line in masked:
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("#["):
            m = CFG_ATTR_RE.match(line)
            if m:
                cfgs.append(m.group(1))
                rest = line[m.end():]
                if not rest.strip():
                    continue
                line = rest
            else:
                cfgs.append(None)
                continue
        m = MOD_DECL_RE.match(line)
        if m:
            if all(c is None or cfg_state_under_test(c) is not False for c in cfgs):
                names.append(m.group(1))
            cfgs = []
            continue
        cfgs = []
    return names


def read_masked(path, base):
    with open(path, encoding="utf-8") as fh:
        lines = fh.read().splitlines()
    rel = os.path.relpath(os.path.realpath(path), os.path.realpath(base))
    rel = rel.replace(os.sep, "/")
    masked = code_mask(lines)
    skip, test_mods = test_module_spans(rel, masked)
    return lines, masked, rel, skip, test_mods


def scan_file(rel, lines, masked, skip):
    hits = []
    for idx in query_hit_lines(masked, skip):
        if idx in skip:
            continue
        symbol = enclosing_symbol(masked, idx)
        hits.append((idx + 1, lines[idx].strip(), symbol))
    return rel, hits


def repo_targets():
    files = []
    try:
        out = subprocess.run(
            [
                "git",
                "-C",
                root,
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                "crates/**/*.rs",
                "apps/**/*.rs",
            ],
            check=True,
            capture_output=True,
        ).stdout.decode("utf-8")
        files = [p for p in out.split("\0") if p]
    except (OSError, subprocess.CalledProcessError):
        for base in ("crates", "apps"):
            for dirpath, _dirs, names in os.walk(os.path.join(root, base)):
                for name in names:
                    files.append(
                        os.path.relpath(os.path.join(dirpath, name), root).replace(
                            os.sep, "/"
                        )
                    )
    return sorted(
        (rel, root)
        for rel in files
        if SCAN_RE.match(rel) and os.path.isfile(os.path.join(root, rel))
    )


def fixture_base(path, is_dir):
    """Fixture base keeping the `crates/<crate>/src/...` or `apps/...` prefix."""
    parts = os.path.normpath(path).split(os.sep)
    for idx, part in enumerate(parts):
        if (
            part in ("crates", "apps")
            and idx + 2 < len(parts)
            and parts[idx + 2] == "src"
            and (idx + 3 < len(parts) or is_dir)
        ):
            return os.sep.join(parts[:idx]) or "."
    return path if is_dir else (os.path.dirname(path) or ".")


def fixture_targets(args):
    targets = []
    for arg in args:
        path = arg if os.path.isabs(arg) else os.path.join(root, arg)
        if os.path.isdir(path):
            base = fixture_base(path, True)
            for dirpath, _dirs, files in os.walk(path):
                for f in sorted(files):
                    if f.endswith(".rs"):
                        targets.append((os.path.join(dirpath, f), base))
        elif os.path.isfile(path):
            targets.append((path, fixture_base(path, False)))
        else:
            fail(f"no such path: {arg}")
    if not targets:
        fail("nothing to scan")
    return targets


def main(argv):
    print_allowlist = "--print-allowlist" in argv
    args = [arg for arg in argv if arg != "--print-allowlist"]
    fixture = bool(args)
    targets = fixture_targets(args) if fixture else repo_targets()

    observed = {}
    first_hit = {}
    owner_count = 0
    crate_counts = {}

    # Out-of-line `#[cfg(test)] mod <name>;` declarations exclude the resolved
    # module file from the production scan: `<dir>/<name>.rs` or
    # `<dir>/<name>/mod.rs` for root/`mod.rs` declarers, and
    # `<dir>/<stem>/<name>.rs` or `<dir>/<stem>/<name>/mod.rs` otherwise.
    # Plain `mod y;` children of an excluded test module are test-only too, so
    # follow them recursively (cycle-safe via `excluded`).
    scanned = []
    excluded = set()
    pending = []
    for path, base in targets:
        lines, masked, rel, skip, test_mods = read_masked(path, base)
        scanned.append((path, lines, masked, rel, skip))
        for name in test_mods:
            pending.extend(module_file_candidates(path, name))
    while pending:
        cand = pending.pop()
        real = os.path.realpath(cand)
        if real in excluded or not os.path.isfile(cand):
            continue
        excluded.add(real)
        with open(cand, encoding="utf-8") as fh:
            child_masked = code_mask(fh.read().splitlines())
        for name in plain_mod_decls(child_masked):
            pending.extend(module_file_candidates(cand, name))

    for path, lines, masked, rel, skip in scanned:
        if os.path.realpath(path) in excluded:
            continue
        rel, hits = scan_file(rel, lines, masked, skip)
        crate = (
            "/".join(rel.split("/")[:2])
            if rel.startswith(("crates/", "apps/"))
            else rel
        )
        for line, text, symbol in hits:
            crate_counts[crate] = crate_counts.get(crate, 0) + 1
            if rel.startswith(OWNER_PREFIX):
                owner_count += 1
                continue
            key = (rel, symbol)
            observed[key] = observed.get(key, 0) + 1
            first_hit.setdefault(key, (line, text))

    if print_allowlist:
        for (rel, symbol), count in sorted(observed.items()):
            print(f"{rel}\t{symbol}\t{count}\t{DEFAULT_DISPOSITION}")
        for msg in errors:
            print(f"FAILED: {msg}")
        return 1 if errors else 0

    if fixture and not allowlist_override:
        allow = {}
    else:
        allow = load_allowlist()

    violations = 0
    for (rel, symbol), count in sorted(observed.items()):
        if (rel, symbol) not in allow:
            violations += 1
            line, _text = first_hit[(rel, symbol)]
            print(
                f"FAILED: unmatched SQL site: {rel}:{line} {symbol} ×{count} — "
                "move the query into crates/nexus-local-db behind a typed "
                "function or port"
            )
            continue
        expected, _disposition, num = allow[(rel, symbol)]
        if count != expected:
            fail(
                f"{allowlist_path}:{num}: count mismatch for {rel} {symbol}: "
                f"observed {count}, expected {expected}"
            )

    for (rel, symbol), (expected, _disposition, num) in sorted(allow.items()):
        if (rel, symbol) not in observed:
            fail(
                f"{allowlist_path}:{num}: stale allowlist row (no matching SQL "
                f"site): {rel} {symbol} (expected {expected})"
            )

    if crate_counts:
        print("SQL sites per crate:")
        for crate, count in sorted(crate_counts.items()):
            print(f"  {crate}: {count}")

    for msg in errors:
        print(f"FAILED: {msg}")

    if violations or errors:
        print(
            f"\nSQL ownership guard FAILED: {violations} unmatched SQL site(s), "
            f"{len(errors)} allowlist/guard error(s). Move new SQL into "
            "crates/nexus-local-db behind a typed function or port. Existing "
            f"out-of-owner sites need an exact row in {allowlist_path}: "
            "path<TAB>symbol<TAB>expected_count<TAB>disposition; the allowlist "
            "only shrinks and --print-allowlist is for snapshot maintenance "
            "only."
        )
    else:
        print(
            f"\nSQL ownership guard OK: {owner_count} owner SQL site(s) in "
            f"crates/nexus-local-db, {sum(observed.values())} allowlisted SQL "
            f"site(s) across {len(allow)} row(s)."
        )

    return 1 if (violations or errors) else 0


try:
    sys.exit(main(sys.argv[1:]))
except SystemExit:
    raise
except Exception as exc:  # annotate, never dump a traceback
    print(f"FAILED: sql ownership guard crashed: {exc!r}")
    sys.exit(1)
PY
