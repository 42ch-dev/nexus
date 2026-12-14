# Daemon API Consumers

## Scope

This page maps every route the standalone TypeScript service in `apps/nexus-service` registers on the `/v1/daemon` surface to the first-party surfaces that quote it, and records the disposition each route carries today: `keep`, `retire` or `unknown`. Route behavior, auth tiers and wire DTO shapes stay owned by [daemon-api-surface-conventions.md](../runtime/daemon-api-surface-conventions.md) and `schemas/daemon-api/`; this page owns the endpoint-to-consumer map and the reproducible count behind it.

## Current state

The service registers 167 route entries across 19 exported `*_ROUTES` arrays, composed by `DOMAIN_ROUTES` in `apps/nexus-service/src/routes.ts`. That composition includes the inline `RUNTIME_ROUTES`, `HOST_ROUTES` and `WORLD_KB_ROUTES` arrays, and `HOST_ROUTES` itself spreads `AGENT_PROFILE_ROUTES` and `AGENT_HOST_CONFIG_ROUTES`. De-duplicating by `(method, normalized path)` leaves 167 rows over 128 distinct paths.

32 paths carry more than one method (25 with two, 7 with three), which places 71 rows on a shared path. Of those rows, 39 are not the path's first row and defer their consumer evidence to it. 164 rows are `keep`, 3 are `retire`, 0 are `unknown`.

First-party consumption sits in the browser/Electron SPA under `apps/web/src`, which reaches the surface through `lib/nexus/browser-client.ts` plus the query keys in `api/queries.ts`. `apps/nexus42/src` carries no live call site: every `/v1/daemon` occurrence there is a doc comment. One desktop probe in `apps/desktop-electron/src/service-controller.ts` calls `/v1/daemon/runtime/health` directly.

## Invariants

- The `*_ROUTES` arrays spread into `DOMAIN_ROUTES` are the endpoint truth. Exported functions in the same modules include helpers and error mappers, so an export count is not an endpoint count.
- Every registered route entry has exactly one row, and every row carries `keep`, `retire` or `unknown` plus a reason.
- `keep` requires a first-party hit. `retire` requires zero first-party hits and an explicitly unresolved third-party status. Anything a count cannot decide is `unknown`.
- Every count on this page comes from the command's output. A number that the command does not print is stale.

## Where it lives

- `apps/nexus-service/src/routes.ts` — `DOMAIN_ROUTES`, `RUNTIME_ROUTES`, `HOST_ROUTES`, `WORLD_KB_ROUTES`.
- `apps/nexus-service/src/{worlds,works,content,knowledge,actors,workspaces,memory,context,presets,patterns,execution,compute,workflow-observation,capabilities,agent-profile,agent-host-config}.ts` — the family arrays.
- `apps/web/src/lib/nexus/browser-client.ts` — the SPA's call sites; `apps/web/src/api/queries.ts` — its query keys.
- `apps/desktop-electron/src/service-controller.ts` — the desktop host's direct runtime probes.
- `schemas/daemon-api/<family>/` and `schemas/core/` — the DTOs behind each route.
- `tooling/check-docs-specs.py` — the corpus guard that reads this page.

## Change obligations

- **Route change.** Adding, removing or renaming a route reruns the command and updates the affected row, its disposition, and every total in `## Current state` and `## Dispositions summary` in the same change.
- **Consumer change.** Gaining the first call site moves a row from `retire` or `unknown` to `keep`; losing the last one moves it the other way. The reason names the file, so the row is checkable without the table's counts.
- **Schema move.** Moving a schema directory updates the route-prefix or family mapping inside the command and the `Backing schema` column together.
- **Row shape.** A new column or a new scanned root changes the command first; the table follows the command's output, never the reverse.

## How to reproduce

Run the block from the repository root of a clean checkout with `python3` 3.9 or later. It enumerates its inputs with `git ls-files`, so untracked or generated files cannot change the evidence. It prints one line per registered route, then the summary lines this page quotes. It exits non-zero when a route array cannot be parsed (an unbalanced declaration, or a method/pattern/family count mismatch), when a route pattern cannot be normalized into a `/v1/daemon` path, or when a resolved schema directory does not exist.

```bash
cd "$(git rev-parse --show-toplevel)" && python3 - <<'PY'
#!/usr/bin/env python3
"""Inventory the `/v1/daemon` routes the TS service registers and their first-party consumers.

Run from the repository root of a clean checkout. Reads only Git-tracked files,
prints one line per registered `(method, path)` pair, then the totals. Exits
non-zero when a route array cannot be parsed, a pattern cannot be normalized
into a path, or a resolved schema directory does not exist.
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path.cwd()
SRC = "apps/nexus-service/src"
DECL = re.compile(r"export const ([A-Z][A-Z0-9_]*_ROUTES)\b[^=\n]*=\s*\[")
LITERAL = re.compile(r"/v1/daemon(?![A-Za-z0-9_.-])")
# Schema directory by route prefix, most specific first. A path that matches no
# prefix falls back to its route family and is printed with a trailing `*`.
ROUTE_SCHEMA = (
    ("/v1/daemon/worlds/{param}/kb/pack/", "kb"),
    ("/v1/daemon/worlds/{param}/kb/", "canvas/world-kb"),
    ("/v1/daemon/worlds/{param}/timeline/", "timeline"),
    ("/v1/daemon/worlds/{param}/findings", "findings"),
    ("/v1/daemon/worlds", "worlds"),
    ("/v1/daemon/works/{param}/findings", "findings"),
    ("/v1/daemon/works", "works"),
    ("/v1/daemon/characters/{param}/memory/", "memory"),
    ("/v1/daemon/characters", "characters"),
    ("/v1/daemon/creators", "creators"),
    ("/v1/daemon/actor-knowledge", "actor-knowledge"),
    ("/v1/daemon/strategies/", "orchestration"),
    ("/v1/daemon/orchestration/", "orchestration"),
    ("/v1/daemon/presets", "preset-management"),
    ("/v1/daemon/findings", "findings"),
    ("/v1/daemon/reading/", "reading"),
    ("/v1/daemon/memory/", "memory"),
    ("/v1/daemon/timeline/", "timeline"),
    ("/v1/daemon/narrative/", "core/narrative"),
    ("/v1/daemon/inspector/", "inspector"),
    ("/v1/daemon/moment-directive", "inspector"),
    ("/v1/daemon/compute/", "compute"),
    ("/v1/daemon/agent-host/", "agent-host"),
    ("/v1/daemon/runtime/", "runtime"),
    ("/v1/daemon/workspaces", "workspace"),
    ("/v1/daemon/workspace", "workspace"),
    ("/v1/daemon/patterns", "patterns"),
    ("/v1/daemon/core/", "core"),
)
# Route family -> schema directory, used only when no route prefix matches.
FAMILY_SCHEMA = {
    "actors": "characters",
    "host": "agent-host",
    "presets": "preset-management",
    "memory": "memory",
    "knowledge": "actor-knowledge",
    "worlds": "worlds",
    "works": "works",
    "content": "works",
    "execution": "orchestration",
    "compute": "compute",
    "world_kb": "canvas/world-kb",
    "workspaces": "workspace",
    "runtime": "runtime",
    "context": "common",
    "workflow_observation": "orchestration",
    "patterns": "patterns",
}
PATTERN = "\x01"  # stands in for exactly one path segment


def tracked(rel_dir, suffixes):
    """Git-tracked paths under `rel_dir` with one of `suffixes`."""
    out = subprocess.run(["git", "ls-files", "-z", "--", rel_dir], capture_output=True, check=True).stdout
    return [p for p in (raw.decode() for raw in out.split(b"\0")) if p and Path(p).suffix in suffixes]


def array_bodies():
    """name -> (file, body) for every `export const X_ROUTES ... = [` block."""
    out = {}
    for rel in tracked(SRC, {".ts"}):
        if Path(rel).parent.as_posix() != SRC:
            continue
        text = (ROOT / rel).read_text(encoding="utf-8")
        for m in DECL.finditer(text):
            end = text.find("\n];", m.end())
            if end < 0:
                sys.exit(f"{rel}: {m.group(1)} has no closing `];`")
            out[m.group(1)] = (Path(rel).name, text[m.end() : end])
    return out


def regex_literal(text, pos):
    """Source of the JS regex literal starting at `pos`."""
    while text[pos] in " \t\n":
        pos += 1
    if text[pos] != "/":
        raise ValueError(f"not a regex literal at offset {pos}")
    pos += 1
    start, in_class = pos, False
    while pos < len(text):
        c = text[pos]
        if c == "\\":
            pos += 2
            continue
        if c == "[":
            in_class = True
        elif c == "]":
            in_class = False
        elif c == "/" and not in_class:
            return text[start:pos]
        pos += 1
    raise ValueError("unterminated regex literal")


def entries(body, where):
    """[(method, regex source, family)] for one array body, in declaration order."""
    methods = re.findall(r"method:\s*'([A-Z]+)'", body)
    families = re.findall(r"family:\s*'([a-z_]+)'", body)
    patterns = [regex_literal(body, m.end() - 1) for m in re.finditer(r"pattern:\s*/", body)]
    if not len(methods) == len(patterns) == len(families):
        sys.exit(f"{where}: {len(methods)} methods, {len(patterns)} patterns, {len(families)} families")
    return list(zip(methods, patterns, families))


def normalize(src, where):
    path = src[1:] if src.startswith("^") else src
    path = path[:-1] if path.endswith("$") else path
    path = path.replace("([^/]+)", "{param}")
    if "(" in path or ")" in path or re.search(r"\\[A-Za-z]", path):
        sys.exit(f"{where}: unhandled pattern syntax {src}")
    path = re.sub(r"\\(.)", r"\1", path)
    if not (path == "/v1/daemon" or path.startswith("/v1/daemon/")):
        sys.exit(f"{where}: path outside /v1/daemon: {path}")
    return path


def expand(names, bodies, order, seen):
    for name in names:
        if name in seen:
            sys.exit(f"{name}: spread twice into the route set")
        seen.add(name)
        if name not in bodies:
            sys.exit(f"{name}: composed but never declared under {SRC}")
        order.append((name, bodies[name][1]))
        expand(re.findall(r"\.\.\.([A-Z][A-Z0-9_]*_ROUTES)", bodies[name][1]), bodies, order, seen)


def skip_js_string(text, i):
    """Index just past the quoted string or template literal starting at `i`."""
    quote, i = text[i], i + 1
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 2
            continue
        if quote == "`" and text.startswith("${", i):
            i = skip_interpolation(text, i + 2)
            continue
        if c == quote:
            return i + 1
        i += 1
    return i


def skip_interpolation(text, i):
    """Index just past a `${...}` body whose `{` was already consumed."""
    depth = 1
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 2
            continue
        if c in "'\"`":
            i = skip_js_string(text, i)
            continue
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return i


def literals(text):
    """`/v1/daemon` tokens, kept whole across template interpolations."""
    out = []
    for m in LITERAL.finditer(text):
        i = m.start()
        while i < len(text):
            c = text[i]
            if c in " \t\n'\"`;":
                break
            if c in "),]}" and not text.startswith("}", i):
                break
            if c == "$" and text.startswith("${", i):
                i = skip_interpolation(text, i + 2)
                continue
            i += 1
        out.append((m.start(), text[m.start() : i]))
    return out


def is_doc_comment(text, start):
    line = text[text.rfind("\n", 0, start) + 1 : start].lstrip()
    return line.startswith(("//", "*", "/*", "///", "//!"))


def scan(rel_dir, suffixes):
    """[(file, literal, is_doc)] for every `/v1/daemon` token in tracked files under a root."""
    hits = []
    for rel in tracked(rel_dir, suffixes):
        text = (ROOT / rel).read_text(encoding="utf-8", errors="replace")
        hits.extend((rel, raw, is_doc_comment(text, start)) for start, raw in literals(text))
    return hits


def schema_for(path, family):
    """(schema directory, derived-by-family flag); prefixes match per path segment."""
    for prefix, directory in sorted(ROUTE_SCHEMA, key=lambda item: len(item[0]), reverse=True):
        base = prefix.rstrip("/")
        if path == base or path.startswith(base + "/") or path.startswith(base + ":"):
            return directory, False
    return FAMILY_SCHEMA.get(family, "-"), True


def path_regex(path):
    """Regex for a normalized route path, where `{param}` matches one segment."""
    parts = [
        r"[^/]+" + re.escape(seg[len("{param}") :]) if seg.startswith("{param}")
        else r"[^/]+" if seg == "{param}"
        else re.escape(seg)
        for seg in path.split("/")
    ]
    return re.compile("^" + "/".join(parts) + "$")


def fill(seg):
    """A consumer segment template, with each param/expression span as one sentinel segment."""
    if re.fullmatch(r":[A-Za-z_][A-Za-z0-9_]*", seg):
        return PATTERN
    out, i = [], 0
    while i < len(seg):
        if seg.startswith("${", i):
            depth, j = 0, i + 1
            while j < len(seg):
                depth += seg[j] == "{"
                depth -= seg[j] == "}"
                if depth == 0:
                    break
                j += 1
            out.append(PATTERN)
            i = j + 1
            continue
        if seg[i] == "{" and "}" in seg[i:]:
            out.append(PATTERN)
            i = seg.index("}", i) + 1
            continue
        out.append(seg[i])
        i += 1
    return "".join(out)


def strip_suffix(literal):
    """Drop a query suffix: a glued template (`/x${params}`) or a plain `?query` after it."""
    if literal.endswith("}"):
        depth, i = 0, len(literal) - 1
        while i >= 0:
            depth += literal[i] == "}"
            depth -= literal[i] == "{"
            if depth == 0:
                break
            i -= 1
        # A whole-segment `${expr}` is a path param; only a glued suffix is a query.
        if i > 1 and literal[i - 1] == "$" and literal[i - 2] != "/":
            literal = literal[: i - 1]
    # A `?` or `#` inside an interpolation is an operator, not a query separator.
    depth = 0
    for i, c in enumerate(literal):
        depth += c == "{"
        depth -= c == "}"
        if depth == 0 and c in "?#":
            literal = literal[:i]
            break
    return literal.rstrip("/") if literal.endswith("/") and literal != "/v1/daemon/" else literal


def matches(route_re, literal):
    return bool(route_re.fullmatch("/".join(fill(s) for s in strip_suffix(literal).split("/"))))


def main():
    bodies = array_bodies()
    order, seen = [], set()
    expand(["DOMAIN_ROUTES"], bodies, order, seen)
    routes = []
    for name, body in order:
        own = entries(body, name)
        if own:
            routes.extend(own)
            print(f"array={name:<30} entries={len(own)}")
    raw = len(routes)
    unique = list(dict.fromkeys((m, normalize(p, f"{m} {p}"), f) for m, p, f in routes))
    regexes = {path: path_regex(path) for _, path, _ in unique}
    methods = {}
    for method, path, _ in unique:
        methods.setdefault(path, []).append(method)

    web = scan("apps/web/src", {".ts", ".tsx"})
    cli = scan("apps/nexus42/src", {".rs"})
    other = []
    for rel_dir in ("apps/desktop-electron/src", "apps/design-studio/src", "packages"):
        other.extend(scan(rel_dir, {".ts", ".tsx", ".rs", ".mjs", ".js"}))

    def attribute(hits):
        """path -> sorted files that quote it (doc comments excluded)."""
        out = {}
        for rel, literal, doc in hits:
            if doc:
                continue
            for path in regexes:
                if matches(regexes[path], literal):
                    out.setdefault(path, set()).add(rel)
        return out

    web_hits, cli_hits, other_hits = attribute(web), attribute(cli), attribute(other)
    print()
    rows, first_seen = 0, {}
    for method, path, family in unique:
        rows += 1
        # A path's consumer evidence is printed once, at its first registered method.
        first = first_seen.setdefault(path, method)
        printed = first == method
        web_files = sorted(web_hits.get(path, ())) if printed else []
        cli_files = sorted(cli_hits.get(path, ())) if printed else []
        other_files = sorted(other_hits.get(path, ())) if printed else []
        schema, fallback = schema_for(path, family)
        if schema != "-" and not any((ROOT / base / schema).is_dir() for base in ("schemas/daemon-api", "schemas")):
            sys.exit(f"{path}: no schema directory for {schema}")
        files = ",".join(web_files + cli_files + other_files)
        mark = "" if printed else f"(path counted on {first} row)"
        print(
            f"{method:<6} {path:<60} family={family:<20} schema={schema + ('*' if fallback else ''):<21}"
            f" web={len(web_files):<2} nexus42={len(cli_files):<2} other={len(other_files):<2} files={files} {mark}".rstrip()
        )

    consumed_paths = {p for p in methods if web_hits.get(p) or cli_hits.get(p) or other_hits.get(p)}
    keep = sum(1 for _, path, _ in unique if path in consumed_paths)
    shared = {p: ms for p, ms in methods.items() if len(ms) > 1}
    print()
    print(f"arrays={len(order) - 1}")
    print(f"raw={raw} total={len(unique)}")
    print(
        f"paths={len(methods)} shared_paths={len(shared)} two_method_paths={sum(1 for m in shared.values() if len(m) == 2)}"
        f" three_method_paths={sum(1 for m in shared.values() if len(m) == 3)}"
        f" rows_on_shared_paths={sum(len(m) for m in shared.values())} deferred_rows={sum(len(m) - 1 for m in shared.values())}"
    )
    print(f"web={sum(len(v) for v in web_hits.values())} nexus42={sum(len(v) for v in cli_hits.values())}"
          f" other={sum(len(v) for v in other_hits.values())}")
    # `unknown` is unreachable: a row is decided by a hit or by its absence in every scanned root.
    print(f"keep={keep} retire={len(unique) - keep} unknown=0")
    print(f"covered={rows}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
PY
```

Full output of that command:

```text
array=WORLD_ROUTES                   entries=16
array=WORK_ROUTES                    entries=16
array=CONTENT_ROUTES                 entries=9
array=KNOWLEDGE_ROUTES               entries=17
array=ACTOR_ROUTES                   entries=24
array=WORKSPACE_ROUTES               entries=4
array=MEMORY_ROUTES                  entries=17
array=CONTEXT_ROUTES                 entries=2
array=PRESET_ROUTES                  entries=21
array=PATTERN_ROUTES                 entries=1
array=EXECUTION_ROUTES               entries=7
array=COMPUTE_ROUTES                 entries=8
array=WORKFLOW_OBSERVATION_ROUTES    entries=1
array=CAPABILITY_ROUTES              entries=1
array=RUNTIME_ROUTES                 entries=4
array=HOST_ROUTES                    entries=11
array=AGENT_PROFILE_ROUTES           entries=2
array=AGENT_HOST_CONFIG_ROUTES       entries=2
array=WORLD_KB_ROUTES                entries=4

GET    /v1/daemon/narrative/worlds                                  family=worlds               schema=core/narrative        web=13 nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/compute/run-studio.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/components/layout/sidebar.test.tsx,apps/web/src/components/memory/soul-section.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/creator-hub-page.test.tsx,apps/web/src/pages/memory-page.test.tsx,apps/web/src/test/handlers.ts
GET    /v1/daemon/narrative/worlds/{param}                          family=worlds               schema=core/narrative        web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds                                            family=worlds               schema=worlds                web=2  nexus42=0  other=0  files=apps/web/src/components/layout/sidebar.test.tsx,apps/web/src/lib/nexus/browser-client.ts
DELETE /v1/daemon/worlds/{param}                                    family=worlds               schema=worlds                web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/forks                              family=worlds               schema=worlds                web=2  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/pack/export                     family=worlds               schema=kb                    web=2  nexus42=0  other=0  files=apps/web/src/components/pack/pack-panel.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/pack/import                     family=worlds               schema=kb                    web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/rules                              family=worlds               schema=worlds                web=5  nexus42=0  other=0  files=apps/web/src/components/worlds/world-rules/rule-form.test.tsx,apps/web/src/components/worlds/world-rules/world-rules-section.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/world-findings-page.test.tsx
POST   /v1/daemon/worlds/{param}/rules                              family=worlds               schema=worlds                web=0  nexus42=0  other=0  files= (path counted on GET row)
PATCH  /v1/daemon/worlds/{param}/rules/{param}                      family=worlds               schema=worlds                web=3  nexus42=0  other=0  files=apps/web/src/components/worlds/world-rules/rule-form.test.tsx,apps/web/src/components/worlds/world-rules/world-rules-section.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/findings                           family=worlds               schema=findings              web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/world-findings-page.test.tsx
GET    /v1/daemon/timeline/overview                                 family=worlds               schema=timeline              web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/timeline/events                    family=worlds               schema=timeline              web=7  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/promote-candidate               family=worlds               schema=canvas/world-kb       web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/patch-relationship              family=worlds               schema=canvas/world-kb       web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/kb/key-blocks/{param}/state        family=worlds               schema=canvas/world-kb       web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/works                                             family=works                schema=works                 web=14 nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/components/layout/sidebar.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapters-page.test.tsx,apps/web/src/pages/creator-hub-page.test.tsx,apps/web/src/pages/findings-page.test.tsx,apps/web/src/test/handlers.ts
POST   /v1/daemon/works                                             family=works                schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/pool                                        family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool                                        family=works                schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/pool/promote                                family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool/archive                                family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/works/pool/inspiration                            family=works                schema=works                 web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/works-inspiration-page.test.tsx
POST   /v1/daemon/works/pool/inspiration                            family=works                schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/pool/inspiration/promote                    family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool/inspiration/archive                    family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}                                     family=works                schema=works                 web=7  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx,apps/web/src/test/handlers.ts
PATCH  /v1/daemon/works/{param}                                     family=works                schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/works/{param}                                     family=works                schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/{param}/inspiration                         family=works                schema=works                 web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/works-inspiration-page.test.tsx
POST   /v1/daemon/works/{param}/completion-lock/release             family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/reconcile-chapters                  family=works                schema=works                 web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}/chapters                            family=content              schema=works                 web=5  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx,apps/web/src/pages/chapters-page.test.tsx,apps/web/src/test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}                    family=content              schema=works                 web=5  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx,apps/web/src/pages/chapters-page.test.tsx,apps/web/src/test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}/outline            family=content              schema=works                 web=4  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}/body               family=content              schema=works                 web=5  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx,apps/web/src/test/handlers.ts
PATCH  /v1/daemon/works/{param}/chapters/{param}                    family=content              schema=works                 web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/{param}/outline                             family=content              schema=works                 web=6  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/outline-page.test.tsx
POST   /v1/daemon/works/{param}/outline/patch                       family=content              schema=works                 web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/chapters/{param}/patch              family=content              schema=works                 web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/timeline/patch                      family=content              schema=works                 web=3  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}/findings                            family=knowledge            schema=findings              web=5  nexus42=0  other=0  files=apps/web/src/api/findings-mutation.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx,apps/web/src/pages/findings-page.test.tsx
POST   /v1/daemon/works/{param}/findings/from-review                family=knowledge            schema=findings              web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/findings                            family=knowledge            schema=findings              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=findings              web=3  nexus42=0  other=0  files=apps/web/src/api/findings-mutation.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=findings              web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=findings              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/findings/stale                                    family=knowledge            schema=findings              web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/findings/batch                                    family=knowledge            schema=findings              web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/findings-page.test.tsx
POST   /v1/daemon/findings/prune                                    family=knowledge            schema=findings              web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/findings/{param}                                  family=knowledge            schema=findings              web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/findings-page.test.tsx
GET    /v1/daemon/reading/progress                                  family=knowledge            schema=reading               web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx
PUT    /v1/daemon/reading/progress                                  family=knowledge            schema=reading               web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/reading/progress                                  family=knowledge            schema=reading               web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/reading/annotations                               family=knowledge            schema=reading               web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx
POST   /v1/daemon/reading/annotations                               family=knowledge            schema=reading               web=0  nexus42=0  other=0  files= (path counted on GET row)
PATCH  /v1/daemon/reading/annotations/{param}                       family=knowledge            schema=reading               web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx
DELETE /v1/daemon/reading/annotations/{param}                       family=knowledge            schema=reading               web=0  nexus42=0  other=0  files= (path counted on PATCH row)
GET    /v1/daemon/characters                                        family=actors               schema=characters            web=3  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters                                        family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/characters/{param}                                family=actors               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}                                family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/characters/{param}/archive                        family=actors               schema=characters            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/restore                        family=actors               schema=characters            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/bindings                       family=actors               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/bindings                       family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/actor-knowledge/view                              family=actors               schema=actor-knowledge       web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/actor-knowledge/entries                           family=actors               schema=actor-knowledge       web=3  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/knowledge                      family=actors               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators                                          family=actors               schema=creators              web=10 nexus42=0  other=0  files=apps/web/src/components/access/auth-recovery.test.tsx,apps/web/src/components/layout/footer-profiles.test.tsx,apps/web/src/components/layout/sidebar.test.tsx,apps/web/src/components/shell/app-module-route.test.tsx,apps/web/src/components/shell/app-shell.test.tsx,apps/web/src/components/shell/profile-switcher.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/creator-hub-page.test.tsx,apps/web/src/pages/settings/settings-agent-section.test.tsx,apps/web/src/pages/settings/settings-shell.test.tsx
POST   /v1/daemon/creators                                          family=actors               schema=creators              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators/active                                   family=actors               schema=creators              web=2  nexus42=0  other=0  files=apps/web/src/components/shell/profile-switcher.test.tsx,apps/web/src/lib/nexus/browser-client.ts
PUT    /v1/daemon/creators/active                                   family=actors               schema=creators              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators/{param}                                  family=actors               schema=creators              web=2  nexus42=0  other=0  files=apps/web/src/components/shell/profile-switcher.test.tsx,apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/creators/{param}                                  family=actors               schema=creators              web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/creators/{param}                                  family=actors               schema=creators              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/workspaces                                        family=workspaces           schema=workspace             web=2  nexus42=0  other=0  files=apps/web/src/components/shell/workspace-chips.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/workspaces                                        family=workspaces           schema=workspace             web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/workspace                                         family=workspaces           schema=workspace             web=2  nexus42=0  other=0  files=apps/web/src/components/shell/workspace-chips.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/workspace/active                                  family=workspaces           schema=workspace             web=2  nexus42=0  other=0  files=apps/web/src/components/shell/workspace-chips.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/pending-review          family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/memory/pending-review          family=memory               schema=memory                web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/characters/{param}/memory/pending-review/count    family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
DELETE /v1/daemon/characters/{param}/memory/pending-review/{param}  family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/review                  family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/memory/fragments               family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/fragments/{param}:promote family=memory               schema=memory                web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/soul/reflect                   family=memory               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/tom                            family=memory               schema=characters            web=2  nexus42=0  other=0  files=apps/web/src/components/developer/characters-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/tom                            family=memory               schema=characters            web=0  nexus42=0  other=0  files= (path counted on POST row)
POST   /v1/daemon/memory/pending-review                             family=memory               schema=memory                web=5  nexus42=0  other=0  files=apps/web/src/api/memory-mutation.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
GET    /v1/daemon/memory/pending-review                             family=memory               schema=memory                web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/memory/pending-review/count                       family=memory               schema=memory                web=5  nexus42=0  other=0  files=apps/web/src/api/memory-mutation.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
DELETE /v1/daemon/memory/pending-review/{param}                     family=memory               schema=memory                web=5  nexus42=0  other=0  files=apps/web/src/api/memory-mutation.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
POST   /v1/daemon/memory/review                                     family=memory               schema=memory                web=4  nexus42=0  other=0  files=apps/web/src/api/memory-mutation.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
GET    /v1/daemon/memory/fragments                                  family=memory               schema=memory                web=6  nexus42=0  other=0  files=apps/web/src/api/memory-mutation.test.tsx,apps/web/src/components/memory/soul-section.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
POST   /v1/daemon/memory/soul/reflect                               family=memory               schema=memory                web=5  nexus42=0  other=0  files=apps/web/src/components/memory/soul-section.test.tsx,apps/web/src/components/soul/soul-panel.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/memory-page.test.tsx
POST   /v1/daemon/inspector/moment                                  family=context              schema=inspector             web=2  nexus42=0  other=0  files=apps/web/src/components/inspector/moment-directive-form.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/moment-directive                                  family=context              schema=inspector             web=2  nexus42=0  other=0  files=apps/web/src/components/inspector/moment-directive-form.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/presets                                           family=presets              schema=preset-management     web=7  nexus42=0  other=0  files=apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/harness/harness-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/preset-profile-page.test.tsx,apps/web/src/pages/schedule-page.test.tsx,apps/web/src/pages/strategy-page.test.tsx
POST   /v1/daemon/presets                                           family=presets              schema=preset-management     web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/presets:validate                                  family=presets              schema=preset-management     web=3  nexus42=0  other=0  files=apps/web/src/components/harness/harness-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/dialogs/validate-preset-dialog.test.tsx
POST   /v1/daemon/presets/{param}:reload                            family=presets              schema=preset-management     web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/presets/{param}                                   family=presets              schema=preset-management     web=3  nexus42=0  other=0  files=apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/presets/{param}                                   family=presets              schema=preset-management     web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/presets/{param}                                   family=presets              schema=preset-management     web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/orchestration/presets                             family=presets              schema=orchestration         web=0  nexus42=0  other=0  files=
GET    /v1/daemon/orchestration/presets/{param}/profile             family=presets              schema=orchestration         web=3  nexus42=0  other=0  files=apps/web/src/components/harness/harness-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/preset-profile-page.test.tsx
POST   /v1/daemon/strategies/{param}/states/{param}/patch           family=presets              schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/transitions/patch              family=presets              schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/states/{param}/prompt/patch    family=presets              schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/workflow-ir                    family=presets              schema=orchestration         web=1  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx
GET    /v1/daemon/strategies/{param}/candidate                      family=presets              schema=orchestration         web=5  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/components/canvas/strategy-canvas/applied-states.test.tsx,apps/web/src/components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/compose                        family=presets              schema=orchestration         web=3  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/generate                       family=presets              schema=orchestration         web=0  nexus42=0  other=0  files=
POST   /v1/daemon/strategies/{param}/simulate                       family=presets              schema=orchestration         web=4  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/__tests__/strategy-canvas-simulate.test.tsx,apps/web/src/lib/canvas/use-simulation-trajectory.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/approve                        family=presets              schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/apply                          family=presets              schema=orchestration         web=4  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/strategy-canvas/applied-states.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/applied                        family=presets              schema=orchestration         web=6  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/components/canvas/strategy-canvas/applied-states.test.tsx,apps/web/src/components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/approvals                      family=presets              schema=orchestration         web=4  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/patterns                                          family=patterns             schema=patterns              web=4  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx,apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/orchestration/schedules                           family=execution            schema=orchestration         web=5  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,apps/web/src/lib/canvas/use-strategy-data.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/schedule-page.test.tsx
GET    /v1/daemon/orchestration/schedules                           family=execution            schema=orchestration         web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/orchestration/schedules/{param}                   family=execution            schema=orchestration         web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
PATCH  /v1/daemon/orchestration/schedules/{param}/core-context      family=execution            schema=orchestration         web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/orchestration/schedules/{param}/signal            family=execution            schema=orchestration         web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/sessions                            family=execution            schema=orchestration         web=9  nexus42=0  other=0  files=apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,apps/web/src/components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/developer/sessions-page.test.tsx,apps/web/src/components/harness/harness-page.test.tsx,apps/web/src/lib/canvas/use-strategy-data.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/session-run-view.test.tsx
GET    /v1/daemon/orchestration/sessions/{param}                    family=execution            schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/compute/modules                                   family=compute              schema=compute               web=10 nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/compute/modules/{param}                           family=compute              schema=compute               web=4  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/compute/run                                       family=compute              schema=compute               web=7  nexus42=0  other=0  files=apps/web/src/api/compute-runs.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/compute/run-studio.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/compute/runs                                      family=compute              schema=compute               web=7  nexus42=0  other=0  files=apps/web/src/api/compute-runs.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/compute/run-studio.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/compute/runs/{param}/accept                       family=compute              schema=compute               web=6  nexus42=0  other=0  files=apps/web/src/api/compute-runs.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/compute/runs/{param}/discard                      family=compute              schema=compute               web=5  nexus42=0  other=0  files=apps/web/src/api/compute-runs.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
DELETE /v1/daemon/compute/runs                                      family=compute              schema=compute               web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/compute/runs/{param}                              family=compute              schema=compute               web=9  nexus42=0  other=0  files=apps/web/src/api/compute-runs.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/compute/run-studio.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/sessions/{param}/events             family=workflow_observation schema=orchestration         web=2  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/capabilities                        family=execution            schema=orchestration         web=3  nexus42=0  other=0  files=apps/web/src/App.tsx,apps/web/src/components/developer/capabilities-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/runtime/health                                    family=runtime              schema=runtime               web=8  nexus42=0  other=1  files=apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/setup/daemon-launch-gate.test.tsx,apps/web/src/lib/nexus/adapter-contract.test.ts,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/lib/nexus/desktop-client.test.ts,apps/web/src/pages/settings/settings-shell.test.tsx,apps/web/src/test/handlers.ts,apps/desktop-electron/src/service-controller.ts
GET    /v1/daemon/runtime/status                                    family=runtime              schema=runtime               web=2  nexus42=0  other=0  files=apps/web/src/lib/canvas/use-strategy-data.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/runtime/cert-fingerprint                          family=runtime              schema=runtime               web=5  nexus42=0  other=0  files=apps/web/src/components/settings/connect-daemon-form.test.tsx,apps/web/src/lib/client-context.test.tsx,apps/web/src/lib/nexus/browser-client.test.ts,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/settings/settings-connection-section.test.tsx
GET    /v1/daemon/daemon/status                                     family=runtime              schema=runtime*              web=2  nexus42=0  other=0  files=apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/health                                 family=host                 schema=agent-host            web=0  nexus42=0  other=0  files=
GET    /v1/daemon/agent-host/providers                              family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/scan                                   family=host                 schema=agent-host            web=12 nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/harness/profile-bar.test.tsx,apps/web/src/components/layout/daemon-status-bar.test.tsx,apps/web/src/components/shell/app-shell.test.tsx,apps/web/src/components/shell/profile-switcher.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/creator-hub-page.test.tsx,apps/web/src/pages/settings/settings-agent-section.test.tsx,apps/web/src/pages/settings/settings-shell.test.tsx
GET    /v1/daemon/agent-host/sessions                               family=host                 schema=agent-host            web=3  nexus42=0  other=0  files=apps/web/src/components/settings/agent-sessions-panel.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/test/msw-server.ts
GET    /v1/daemon/agent-host/sessions/{param}                       family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/operations/{param}                     family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/sessions                               family=host                 schema=agent-host            web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/agent-host/sessions/{param}                       family=host                 schema=agent-host            web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/agent-host/sessions/{param}/operations            family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/operations/{param}                     family=host                 schema=agent-host            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/agent-host/sessions/{param}/events                family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/profile                                family=host                 schema=agent-host            web=7  nexus42=0  other=0  files=apps/web/src/api/saved-agent-profile.test.tsx,apps/web/src/components/developer/hub-cards.test.tsx,apps/web/src/components/harness/harness-page.test.tsx,apps/web/src/components/harness/profile-bar.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/settings/settings-agent-section.test.tsx,apps/web/src/test/msw-server.ts
PUT    /v1/daemon/agent-host/profile                                family=host                 schema=agent-host            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/agent-host/config                                 family=host                 schema=agent-host            web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
PUT    /v1/daemon/agent-host/config                                 family=host                 schema=agent-host            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/worlds/{param}/kb/graph                           family=world_kb             schema=canvas/world-kb       web=11 nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,apps/web/src/components/canvas/timeline-canvas/__tests__/timeline-write-boundary.test.tsx,apps/web/src/components/compute/run-studio.test.tsx,apps/web/src/components/developer/modules-page.test.tsx,apps/web/src/lib/nexus/browser-client.ts,apps/web/src/pages/chapter-page.test.tsx
POST   /v1/daemon/worlds/{param}/kb/patch-entity                    family=world_kb             schema=canvas/world-kb       web=2  nexus42=0  other=0  files=apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/kb/candidates                      family=world_kb             schema=canvas/world-kb       web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts
GET    /v1/daemon/core/changes                                      family=world_kb             schema=core                  web=1  nexus42=0  other=0  files=apps/web/src/lib/nexus/browser-client.ts

arrays=19
raw=167 total=167
paths=128 shared_paths=32 two_method_paths=25 three_method_paths=7 rows_on_shared_paths=71 deferred_rows=39
web=412 nexus42=0 other=1
keep=164 retire=3 unknown=0
covered=167
```

## Consumers

- **Roots.** `apps/web/src` (`*.ts`, `*.tsx`) is the SPA and covers the desktop shell, which hosts the same bundle. `apps/nexus42/src` (`*.rs`) is the CLI. A cross-check covers `apps/desktop-electron/src`, `packages/**` and the retired `apps/design-studio/src` (`*.ts`, `*.tsx`, `*.rs`, `*.mjs`, `*.js`) so a route consumed outside the SPA is not mistaken for an unconsumed one; the retired root contributes zero files since 2026-12-14 and is kept only so the historical count stays comparable.
- **A hit** is one `(file, path)` pair: a file that quotes the path counts once for that path, however many times the literal appears. `web=`, `nexus42=` and `other=` are hit counts; `other=` covers the cross-check roots, which include the desktop host's own probe calls.
- **What is not a consumer.** Comment lines (including generated-contract and CHANGELOG prose) are skipped, so a path named only in documentation does not count as a call site. The service's own suites under `apps/nexus-service/tests` exercise routes; they do not consume the contract, so they are excluded.
- **Matching.** A route `{param}` matches exactly one non-empty path segment. A consumer segment written as `:name`, `{name}` or `${expression}` is one segment too, and a `${...}` expression glued to the last segment is a query template rather than a segment. Interpolation is parsed with brace balance, so an expression containing spaces, operators, nested braces or a nested template still yields the whole path. Method, request body and query parameters are not part of the match: a path literal does not carry them.
- **Columns.** `Backing schema` is best-effort and is resolved by route prefix first: prefixes are matched on path-segment boundaries (the next character must be `/`, `:` or the end of the path), longest prefix first, so `/v1/daemon/works` never claims `/v1/daemon/workspaces`. A cell marked `*` is the family fallback, used only when no prefix matched. `Consumers` counts hits from `apps/web/src` (`web`) and `apps/nexus42/src` (`nexus42`); `other` appears only where a cross-check root hits. A row that shares its path with another method prints the evidence on the path's first row and `—` here.
- **Reasons.** A `keep` reason lists up to two files per bucket, production files first, and closes with `(+K more)` only when K files of that bucket are unnamed, so named files plus K equal that bucket's count. Every reason path is repository-root-relative (`apps/web/src/...`, `apps/desktop-electron/src/...`, `packages/...`), so `git ls-files <path>` resolves it.
- **Third-party status.** This repository cannot observe third-party callers, so it is unresolved for every route and is restated on each `retire` row, where the disposition depends on it.
- **Summary fields.** `arrays=` counts the `*_ROUTES` arrays reached through `DOMAIN_ROUTES`, `total=` the de-duplicated rows, `paths=` the distinct paths, `rows_on_shared_paths=` the rows on a path with more than one method, `deferred_rows=` the rows that are not their path's first, and `covered=` the rows printed.

## Inventory

| Method | Path | Backing schema | Consumers | Disposition | Reason |
|---|---|---|---|---|---|
| GET | `/v1/daemon/narrative/worlds` | `core/narrative` | web 13 | keep | web 13: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+11 more) |
| GET | `/v1/daemon/narrative/worlds/{param}` | `core/narrative` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds` | `worlds` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/layout/sidebar.test.tsx` |
| DELETE | `/v1/daemon/worlds/{param}` | `worlds` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds/{param}/forks` | `worlds` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx` |
| POST | `/v1/daemon/worlds/{param}/kb/pack/export` | `kb` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/pack/pack-panel.test.tsx` |
| POST | `/v1/daemon/worlds/{param}/kb/pack/import` | `kb` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/rules` | `worlds` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/worlds/world-rules/rule-form.test.tsx` (+3 more) |
| POST | `/v1/daemon/worlds/{param}/rules` | `worlds` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| PATCH | `/v1/daemon/worlds/{param}/rules/{param}` | `worlds` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/worlds/world-rules/rule-form.test.tsx` (+1 more) |
| GET | `/v1/daemon/worlds/{param}/findings` | `findings` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| GET | `/v1/daemon/timeline/overview` | `timeline` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/timeline/events` | `timeline` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx` (+5 more) |
| POST | `/v1/daemon/worlds/{param}/kb/promote-candidate` | `canvas/world-kb` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds/{param}/kb/patch-relationship` | `canvas/world-kb` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/kb/key-blocks/{param}/state` | `canvas/world-kb` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| GET | `/v1/daemon/works` | `works` | web 14 | keep | web 14: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+12 more) |
| POST | `/v1/daemon/works` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/pool` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/pool/promote` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool/archive` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/pool/inspiration` | `works` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/pages/works-inspiration-page.test.tsx` |
| POST | `/v1/daemon/works/pool/inspiration` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/pool/inspiration/promote` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool/inspiration/archive` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/{param}` | `works` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+5 more) |
| PATCH | `/v1/daemon/works/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/works/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/{param}/inspiration` | `works` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/pages/works-inspiration-page.test.tsx` |
| POST | `/v1/daemon/works/{param}/completion-lock/release` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/{param}/reconcile-chapters` | `works` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/{param}/chapters` | `works` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+3 more) |
| GET | `/v1/daemon/works/{param}/chapters/{param}` | `works` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+3 more) |
| GET | `/v1/daemon/works/{param}/chapters/{param}/outline` | `works` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+2 more) |
| GET | `/v1/daemon/works/{param}/chapters/{param}/body` | `works` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+3 more) |
| PATCH | `/v1/daemon/works/{param}/chapters/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/{param}/outline` | `works` | web 6 | keep | web 6: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx` (+4 more) |
| POST | `/v1/daemon/works/{param}/outline/patch` | `works` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` |
| POST | `/v1/daemon/works/{param}/chapters/{param}/patch` | `works` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` |
| POST | `/v1/daemon/works/{param}/timeline/patch` | `works` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx` (+1 more) |
| GET | `/v1/daemon/works/{param}/findings` | `findings` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/findings-mutation.test.tsx` (+3 more) |
| POST | `/v1/daemon/works/{param}/findings/from-review` | `findings` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/{param}/findings` | `findings` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/{param}/findings/{param}` | `findings` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/findings-mutation.test.tsx` (+1 more) |
| PATCH | `/v1/daemon/works/{param}/findings/{param}` | `findings` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/works/{param}/findings/{param}` | `findings` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/findings/stale` | `findings` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/findings/batch` | `findings` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| POST | `/v1/daemon/findings/prune` | `findings` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/findings/{param}` | `findings` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| GET | `/v1/daemon/reading/progress` | `reading` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| PUT | `/v1/daemon/reading/progress` | `reading` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/reading/progress` | `reading` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/reading/annotations` | `reading` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| POST | `/v1/daemon/reading/annotations` | `reading` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| PATCH | `/v1/daemon/reading/annotations/{param}` | `reading` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| DELETE | `/v1/daemon/reading/annotations/{param}` | `reading` | — | keep | same path as `PATCH`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters` | `characters` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` (+1 more) |
| POST | `/v1/daemon/characters` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| PATCH | `/v1/daemon/characters/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/characters/{param}/archive` | `characters` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/characters/{param}/restore` | `characters` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/characters/{param}/bindings` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| GET | `/v1/daemon/characters/{param}/bindings` | `characters` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/actor-knowledge/view` | `actor-knowledge` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| POST | `/v1/daemon/actor-knowledge/entries` | `actor-knowledge` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` (+1 more) |
| GET | `/v1/daemon/characters/{param}/knowledge` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| GET | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| PATCH | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators` | `creators` | web 10 | keep | web 10: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/access/auth-recovery.test.tsx` (+8 more) |
| POST | `/v1/daemon/creators` | `creators` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators/active` | `creators` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/shell/profile-switcher.test.tsx` |
| PUT | `/v1/daemon/creators/active` | `creators` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators/{param}` | `creators` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/shell/profile-switcher.test.tsx` |
| PATCH | `/v1/daemon/creators/{param}` | `creators` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/creators/{param}` | `creators` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/workspaces` | `workspace` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/shell/workspace-chips.test.tsx` |
| POST | `/v1/daemon/workspaces` | `workspace` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/workspace` | `workspace` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/shell/workspace-chips.test.tsx` |
| POST | `/v1/daemon/workspace/active` | `workspace` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/shell/workspace-chips.test.tsx` |
| POST | `/v1/daemon/characters/{param}/memory/pending-review` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| GET | `/v1/daemon/characters/{param}/memory/pending-review` | `memory` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}/memory/pending-review/count` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| DELETE | `/v1/daemon/characters/{param}/memory/pending-review/{param}` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| POST | `/v1/daemon/characters/{param}/memory/review` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| GET | `/v1/daemon/characters/{param}/memory/fragments` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| POST | `/v1/daemon/characters/{param}/memory/fragments/{param}:promote` | `memory` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| POST | `/v1/daemon/characters/{param}/soul/reflect` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| POST | `/v1/daemon/characters/{param}/tom` | `characters` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/characters-page.test.tsx` |
| GET | `/v1/daemon/characters/{param}/tom` | `characters` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/memory/pending-review` | `memory` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/memory-mutation.test.tsx` (+3 more) |
| GET | `/v1/daemon/memory/pending-review` | `memory` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/memory/pending-review/count` | `memory` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/memory-mutation.test.tsx` (+3 more) |
| DELETE | `/v1/daemon/memory/pending-review/{param}` | `memory` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/memory-mutation.test.tsx` (+3 more) |
| POST | `/v1/daemon/memory/review` | `memory` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/memory-mutation.test.tsx` (+2 more) |
| GET | `/v1/daemon/memory/fragments` | `memory` | web 6 | keep | web 6: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/memory-mutation.test.tsx` (+4 more) |
| POST | `/v1/daemon/memory/soul/reflect` | `memory` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/memory/soul-section.test.tsx` (+3 more) |
| POST | `/v1/daemon/inspector/moment` | `inspector` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/inspector/moment-directive-form.test.tsx` |
| POST | `/v1/daemon/moment-directive` | `inspector` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/inspector/moment-directive-form.test.tsx` |
| GET | `/v1/daemon/presets` | `preset-management` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/hub-cards.test.tsx` (+5 more) |
| POST | `/v1/daemon/presets` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/presets:validate` | `preset-management` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/harness/harness-page.test.tsx` (+1 more) |
| POST | `/v1/daemon/presets/{param}:reload` | `preset-management` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/presets/{param}` | `preset-management` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/adapter-contract.test.ts` (+1 more) |
| PATCH | `/v1/daemon/presets/{param}` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/presets/{param}` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/orchestration/presets` | `orchestration` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| GET | `/v1/daemon/orchestration/presets/{param}/profile` | `orchestration` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/harness/harness-page.test.tsx` (+1 more) |
| POST | `/v1/daemon/strategies/{param}/states/{param}/patch` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| POST | `/v1/daemon/strategies/{param}/transitions/patch` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| POST | `/v1/daemon/strategies/{param}/states/{param}/prompt/patch` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| GET | `/v1/daemon/strategies/{param}/workflow-ir` | `orchestration` | web 1 | keep | web test only 1: `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` |
| GET | `/v1/daemon/strategies/{param}/candidate` | `orchestration` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+3 more) |
| POST | `/v1/daemon/strategies/{param}/compose` | `orchestration` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+1 more) |
| POST | `/v1/daemon/strategies/{param}/generate` | `orchestration` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| POST | `/v1/daemon/strategies/{param}/simulate` | `orchestration` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+2 more) |
| POST | `/v1/daemon/strategies/{param}/approve` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` |
| POST | `/v1/daemon/strategies/{param}/apply` | `orchestration` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+2 more) |
| GET | `/v1/daemon/strategies/{param}/applied` | `orchestration` | web 6 | keep | web 6: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+4 more) |
| GET | `/v1/daemon/strategies/{param}/approvals` | `orchestration` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+2 more) |
| GET | `/v1/daemon/patterns` | `patterns` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-compose.test.tsx` (+2 more) |
| POST | `/v1/daemon/orchestration/schedules` | `orchestration` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx` (+3 more) |
| GET | `/v1/daemon/orchestration/schedules` | `orchestration` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/orchestration/schedules/{param}` | `orchestration` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/orchestration/schedules/{param}/core-context` | `orchestration` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/orchestration/schedules/{param}/signal` | `orchestration` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/orchestration/sessions` | `orchestration` | web 9 | keep | web 9: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx` (+7 more) |
| GET | `/v1/daemon/orchestration/sessions/{param}` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| GET | `/v1/daemon/compute/modules` | `compute` | web 10 | keep | web 10: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx` (+8 more) |
| GET | `/v1/daemon/compute/modules/{param}` | `compute` | web 4 | keep | web 4: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx` (+2 more) |
| POST | `/v1/daemon/compute/run` | `compute` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/compute-runs.test.tsx` (+5 more) |
| GET | `/v1/daemon/compute/runs` | `compute` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/compute-runs.test.tsx` (+5 more) |
| POST | `/v1/daemon/compute/runs/{param}/accept` | `compute` | web 6 | keep | web 6: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/compute-runs.test.tsx` (+4 more) |
| POST | `/v1/daemon/compute/runs/{param}/discard` | `compute` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/compute-runs.test.tsx` (+3 more) |
| DELETE | `/v1/daemon/compute/runs` | `compute` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/compute/runs/{param}` | `compute` | web 9 | keep | web 9: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/api/compute-runs.test.tsx` (+7 more) |
| GET | `/v1/daemon/orchestration/sessions/{param}/events` | `orchestration` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/nexus/browser-client.test.ts` |
| GET | `/v1/daemon/orchestration/capabilities` | `orchestration` | web 3 | keep | web 3: `apps/web/src/App.tsx`, `apps/web/src/lib/nexus/browser-client.ts` (+1 more) |
| GET | `/v1/daemon/runtime/health` | `runtime` | web 8 · other 1 | keep | web 8: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/handlers.ts` (+6 more); other 1: `apps/desktop-electron/src/service-controller.ts` |
| GET | `/v1/daemon/runtime/status` | `runtime` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/lib/canvas/use-strategy-data.test.tsx` |
| GET | `/v1/daemon/runtime/cert-fingerprint` | `runtime` | web 5 | keep | web 5: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/settings/connect-daemon-form.test.tsx` (+3 more) |
| GET | `/v1/daemon/daemon/status` | `runtime` * | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/developer/hub-cards.test.tsx` |
| GET | `/v1/daemon/agent-host/health` | `agent-host` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| GET | `/v1/daemon/agent-host/providers` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/scan` | `agent-host` | web 12 | keep | web 12: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx` (+10 more) |
| GET | `/v1/daemon/agent-host/sessions` | `agent-host` | web 3 | keep | web 3: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/msw-server.ts` (+1 more) |
| GET | `/v1/daemon/agent-host/sessions/{param}` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/agent-host/operations/{param}` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/sessions` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/agent-host/sessions/{param}` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/agent-host/sessions/{param}/operations` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/operations/{param}` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/agent-host/sessions/{param}/events` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/agent-host/profile` | `agent-host` | web 7 | keep | web 7: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/test/msw-server.ts` (+5 more) |
| PUT | `/v1/daemon/agent-host/profile` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/agent-host/config` | `agent-host` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| PUT | `/v1/daemon/agent-host/config` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/worlds/{param}/kb/graph` | `canvas/world-kb` | web 11 | keep | web 11: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx` (+9 more) |
| POST | `/v1/daemon/worlds/{param}/kb/patch-entity` | `canvas/world-kb` | web 2 | keep | web 2: `apps/web/src/lib/nexus/browser-client.ts`, `apps/web/src/components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx` |
| GET | `/v1/daemon/worlds/{param}/kb/candidates` | `canvas/world-kb` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/core/changes` | `core` | web 1 | keep | web 1: `apps/web/src/lib/nexus/browser-client.ts` |

`*` marks a family-derived schema mapping: `/v1/daemon/daemon/status`.

## Dispositions summary

- `keep` — 164 rows
- `retire` — 3 rows
- `unknown` — 0 rows
- total — 167 rows

`retire` requires zero first-party hits and an unresolved third-party status; each row below meets the first condition and restates the second:

- `GET /v1/daemon/orchestration/presets` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.
- `POST /v1/daemon/strategies/{param}/generate` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.
- `GET /v1/daemon/agent-host/health` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.

`unknown` has no rows: a row is decided by a hit or by its absence in all scanned roots. A `keep` row marked `web test only` quotes only test files, so no production module names that path today.

32 paths carry more than one method, which puts 71 rows on a shared path and leaves 39 of them deferring their evidence. Those rows take the path's disposition, because a consumer literal identifies a path and not an HTTP method.
