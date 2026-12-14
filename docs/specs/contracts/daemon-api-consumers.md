# Daemon API Consumers

## Scope

This page maps every route the standalone TypeScript service in `apps/nexus-service` registers on the `/v1/daemon` surface to the first-party surfaces that quote it, and records the disposition each route carries today: `keep`, `retire` or `unknown`. Route behavior, auth tiers and wire DTO shapes stay owned by [daemon-api-surface-conventions.md](../runtime/daemon-api-surface-conventions.md) and `schemas/daemon-api/`; this page owns the endpoint-to-consumer map and the reproducible count behind it.

## Current state

The service registers 167 route entries across 19 exported `*_ROUTES` arrays, composed by `DOMAIN_ROUTES` in `apps/nexus-service/src/routes.ts`. That composition includes the inline `RUNTIME_ROUTES`, `HOST_ROUTES` and `WORLD_KB_ROUTES` arrays, and `HOST_ROUTES` itself spreads `AGENT_PROFILE_ROUTES` and `AGENT_HOST_CONFIG_ROUTES`. De-duplicating by `(method, normalized path)` leaves 167 rows over 128 distinct paths, so 39 rows share their path with another method and print their consumer evidence on the path's first row.

First-party consumption sits in the browser/Electron SPA under `apps/web/src`, which reaches the surface through `lib/nexus/browser-client.ts` plus the query keys in `api/queries.ts`. `apps/nexus42/src` carries no live call site: every `/v1/daemon` occurrence there is a doc comment. One desktop probe in `apps/desktop-electron/src/service-controller.ts` calls `/v1/daemon/runtime/health` directly.

The command below prints `raw=167 total=167`, `covered=167`, `web=411`, `nexus42=0` and `other=1`. 164 rows are `keep`, 3 are `retire`, 0 are `unknown`.

## How to reproduce

Run the block from the repository root with `python3` 3.9 or later. It reads only tracked files, prints one line per registered route, and exits non-zero if the row count disagrees with the de-duplicated total.

```bash
cd "$(git rev-parse --show-toplevel)" && python3 - <<'PY'
#!/usr/bin/env python3
"""Inventory the `/v1/daemon` routes the TS service registers and their first-party consumers.

Run from the repository root. One output line per registered `(method, path)` pair,
then the totals. Exits non-zero when the row count disagrees with the route total.
"""
import re
import sys
from pathlib import Path

ROOT = Path.cwd()
SRC = ROOT / "apps/nexus-service/src"
DECL = re.compile(r"export const ([A-Z][A-Z0-9_]*_ROUTES)\b[^=\n]*=\s*\[")
LITERAL = re.compile(r"/v1/daemon(?![A-Za-z0-9_.-])")
# Route family -> the schema directory that owns its request/response DTOs.
SCHEMA_DIR = {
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


def array_bodies():
    """name -> (file, body) for every `export const X_ROUTES ... = [` block."""
    out = {}
    for path in sorted(SRC.glob("*.ts")):
        text = path.read_text(encoding="utf-8")
        for m in DECL.finditer(text):
            end = text.find("\n];", m.end())
            if end < 0:
                sys.exit(f"{path.name}: {m.group(1)} has no closing `];`")
            out[m.group(1)] = (path.name, text[m.end() : end])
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


def literals(text):
    """`/v1/daemon...` tokens, each cut at the end of its quoting/template context."""
    out = []
    for m in LITERAL.finditer(text):
        i, depth = m.start(), 0
        while i < len(text):
            c = text[i]
            if c in " \t\n'\"`;" or (c in "),]}" and depth == 0):
                break
            depth += c == "{"
            depth -= c == "}"
            i += 1
        out.append((m.start(), text[m.start() : i]))
    return out


def is_doc_comment(text, start):
    line = text[text.rfind("\n", 0, start) + 1 : start].lstrip()
    return line.startswith(("//", "*", "/*", "///", "//!"))


def scan(rel_dir, suffixes):
    """[(file, literal, is_doc)] for every `/v1/daemon` token under one directory."""
    hits, base = [], ROOT / rel_dir
    if not base.is_dir():
        return hits
    for path in sorted(base.rglob("*")):
        if not (path.is_file() and path.suffix in suffixes):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        hits.extend((path.relative_to(base).as_posix(), raw, is_doc_comment(text, start)) for start, raw in literals(text))
    return hits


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
            j = seg.index("}", i)
            out.append(PATTERN)
            i = j + 1
            continue
        out.append(seg[i])
        i += 1
    return "".join(out)


def strip_suffix(literal):
    """Drop a trailing query template glued to the path: `/x${params}` -> `/x`."""
    literal = literal.split("?", 1)[0].split("#", 1)[0]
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
        files = ",".join(web_files + cli_files + other_files)
        mark = "" if printed else f"(path counted on {first} row)"
        print(
            f"{method:<6} {path:<60} family={family:<20} schema={SCHEMA_DIR.get(family, '-'):<20}"
            f" web={len(web_files):<2} nexus42={len(cli_files):<2} other={len(other_files):<2} files={files} {mark}".rstrip()
        )

    print()
    print(f"raw={raw} total={len(unique)}")
    print(
        f"web={sum(len(v) for v in web_hits.values())} nexus42={sum(len(v) for v in cli_hits.values())}"
        f" other={sum(len(v) for v in other_hits.values())}"
    )
    print(f"covered={rows}")
    return 0 if rows == len(unique) else 1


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

GET    /v1/daemon/narrative/worlds                                  family=worlds               schema=worlds               web=13 nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/compute/run-studio.test.tsx,components/developer/modules-page.test.tsx,components/layout/sidebar.test.tsx,components/memory/soul-section.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/browser-client.ts,pages/creator-hub-page.test.tsx,pages/memory-page.test.tsx,test/handlers.ts
GET    /v1/daemon/narrative/worlds/{param}                          family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/worlds                                            family=worlds               schema=worlds               web=2  nexus42=0  other=0  files=components/layout/sidebar.test.tsx,lib/nexus/browser-client.ts
DELETE /v1/daemon/worlds/{param}                                    family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/forks                              family=worlds               schema=worlds               web=2  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/pack/export                     family=worlds               schema=worlds               web=2  nexus42=0  other=0  files=components/pack/pack-panel.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/pack/import                     family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/rules                              family=worlds               schema=worlds               web=5  nexus42=0  other=0  files=components/worlds/world-rules/rule-form.test.tsx,components/worlds/world-rules/world-rules-section.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/world-findings-page.test.tsx
POST   /v1/daemon/worlds/{param}/rules                              family=worlds               schema=worlds               web=0  nexus42=0  other=0  files= (path counted on GET row)
PATCH  /v1/daemon/worlds/{param}/rules/{param}                      family=worlds               schema=worlds               web=3  nexus42=0  other=0  files=components/worlds/world-rules/rule-form.test.tsx,components/worlds/world-rules/world-rules-section.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/findings                           family=worlds               schema=worlds               web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/world-findings-page.test.tsx
GET    /v1/daemon/timeline/overview                                 family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/timeline/events                    family=worlds               schema=worlds               web=7  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/promote-candidate               family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/worlds/{param}/kb/patch-relationship              family=worlds               schema=worlds               web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/kb/key-blocks/{param}/state        family=worlds               schema=worlds               web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/works                                             family=works                schema=works                web=14 nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,components/layout/sidebar.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/chapters-page.test.tsx,pages/creator-hub-page.test.tsx,pages/findings-page.test.tsx,test/handlers.ts
POST   /v1/daemon/works                                             family=works                schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/pool                                        family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool                                        family=works                schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/pool/promote                                family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool/archive                                family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/works/pool/inspiration                            family=works                schema=works                web=2  nexus42=0  other=0  files=lib/nexus/browser-client.ts,pages/works-inspiration-page.test.tsx
POST   /v1/daemon/works/pool/inspiration                            family=works                schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/pool/inspiration/promote                    family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/works/pool/inspiration/archive                    family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}                                     family=works                schema=works                web=7  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx,test/handlers.ts
PATCH  /v1/daemon/works/{param}                                     family=works                schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/works/{param}                                     family=works                schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/works/{param}/inspiration                         family=works                schema=works                web=2  nexus42=0  other=0  files=lib/nexus/browser-client.ts,pages/works-inspiration-page.test.tsx
POST   /v1/daemon/works/{param}/completion-lock/release             family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/reconcile-chapters                  family=works                schema=works                web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}/chapters                            family=content              schema=works                web=5  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx,pages/chapters-page.test.tsx,test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}                    family=content              schema=works                web=5  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx,pages/chapters-page.test.tsx,test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}/outline            family=content              schema=works                web=4  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,test/handlers.ts
GET    /v1/daemon/works/{param}/chapters/{param}/body               family=content              schema=works                web=5  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx,test/handlers.ts
PATCH  /v1/daemon/works/{param}/chapters/{param}                    family=content              schema=works                web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/{param}/outline                             family=content              schema=works                web=6  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/outline-page.test.tsx
POST   /v1/daemon/works/{param}/outline/patch                       family=content              schema=works                web=2  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/chapters/{param}/patch              family=content              schema=works                web=2  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/timeline/patch                      family=content              schema=works                web=3  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/works/{param}/findings                            family=knowledge            schema=actor-knowledge      web=5  nexus42=0  other=0  files=api/findings-mutation.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx,pages/findings-page.test.tsx
POST   /v1/daemon/works/{param}/findings/from-review                family=knowledge            schema=actor-knowledge      web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/works/{param}/findings                            family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=api/findings-mutation.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts
PATCH  /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/works/{param}/findings/{param}                    family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/findings/stale                                    family=knowledge            schema=actor-knowledge      web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
PATCH  /v1/daemon/findings/batch                                    family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/findings-page.test.tsx
POST   /v1/daemon/findings/prune                                    family=knowledge            schema=actor-knowledge      web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/findings/{param}                                  family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/findings-page.test.tsx
GET    /v1/daemon/reading/progress                                  family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx
PUT    /v1/daemon/reading/progress                                  family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/reading/progress                                  family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/reading/annotations                               family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx
POST   /v1/daemon/reading/annotations                               family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on GET row)
PATCH  /v1/daemon/reading/annotations/{param}                       family=knowledge            schema=actor-knowledge      web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/chapter-page.test.tsx
DELETE /v1/daemon/reading/annotations/{param}                       family=knowledge            schema=actor-knowledge      web=0  nexus42=0  other=0  files= (path counted on PATCH row)
GET    /v1/daemon/characters                                        family=actors               schema=characters           web=3  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/characters                                        family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/characters/{param}                                family=actors               schema=characters           web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}                                family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/characters/{param}/archive                        family=actors               schema=characters           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/restore                        family=actors               schema=characters           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/bindings                       family=actors               schema=characters           web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/bindings                       family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/characters/{param}/bindings/{param}               family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/actor-knowledge/view                              family=actors               schema=characters           web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/actor-knowledge/entries                           family=actors               schema=characters           web=3  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/knowledge                      family=actors               schema=characters           web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters           web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
PATCH  /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/characters/{param}/knowledge/{param}              family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators                                          family=actors               schema=characters           web=10 nexus42=0  other=0  files=components/access/auth-recovery.test.tsx,components/layout/footer-profiles.test.tsx,components/layout/sidebar.test.tsx,components/shell/app-module-route.test.tsx,components/shell/app-shell.test.tsx,components/shell/profile-switcher.test.tsx,lib/nexus/browser-client.ts,pages/creator-hub-page.test.tsx,pages/settings/settings-agent-section.test.tsx,pages/settings/settings-shell.test.tsx
POST   /v1/daemon/creators                                          family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators/active                                   family=actors               schema=characters           web=2  nexus42=0  other=0  files=components/shell/profile-switcher.test.tsx,lib/nexus/browser-client.ts
PUT    /v1/daemon/creators/active                                   family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/creators/{param}                                  family=actors               schema=characters           web=2  nexus42=0  other=0  files=components/shell/profile-switcher.test.tsx,lib/nexus/browser-client.ts
PATCH  /v1/daemon/creators/{param}                                  family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/creators/{param}                                  family=actors               schema=characters           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/workspaces                                        family=workspaces           schema=workspace            web=2  nexus42=0  other=0  files=components/shell/workspace-chips.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/workspaces                                        family=workspaces           schema=workspace            web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/workspace                                         family=workspaces           schema=workspace            web=2  nexus42=0  other=0  files=components/shell/workspace-chips.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/workspace/active                                  family=workspaces           schema=workspace            web=2  nexus42=0  other=0  files=components/shell/workspace-chips.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/pending-review          family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/memory/pending-review          family=memory               schema=memory               web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/characters/{param}/memory/pending-review/count    family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
DELETE /v1/daemon/characters/{param}/memory/pending-review/{param}  family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/review                  family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/memory/fragments               family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/memory/fragments/{param}:promote family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/soul/reflect                   family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/characters/{param}/tom                            family=memory               schema=memory               web=2  nexus42=0  other=0  files=components/developer/characters-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/characters/{param}/tom                            family=memory               schema=memory               web=0  nexus42=0  other=0  files= (path counted on POST row)
POST   /v1/daemon/memory/pending-review                             family=memory               schema=memory               web=5  nexus42=0  other=0  files=api/memory-mutation.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
GET    /v1/daemon/memory/pending-review                             family=memory               schema=memory               web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/memory/pending-review/count                       family=memory               schema=memory               web=5  nexus42=0  other=0  files=api/memory-mutation.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
DELETE /v1/daemon/memory/pending-review/{param}                     family=memory               schema=memory               web=5  nexus42=0  other=0  files=api/memory-mutation.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
POST   /v1/daemon/memory/review                                     family=memory               schema=memory               web=4  nexus42=0  other=0  files=api/memory-mutation.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
GET    /v1/daemon/memory/fragments                                  family=memory               schema=memory               web=6  nexus42=0  other=0  files=api/memory-mutation.test.tsx,components/memory/soul-section.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
POST   /v1/daemon/memory/soul/reflect                               family=memory               schema=memory               web=5  nexus42=0  other=0  files=components/memory/soul-section.test.tsx,components/soul/soul-panel.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/memory-page.test.tsx
POST   /v1/daemon/inspector/moment                                  family=context              schema=common               web=2  nexus42=0  other=0  files=components/inspector/moment-directive-form.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/moment-directive                                  family=context              schema=common               web=2  nexus42=0  other=0  files=components/inspector/moment-directive-form.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/presets                                           family=presets              schema=preset-management    web=7  nexus42=0  other=0  files=components/developer/hub-cards.test.tsx,components/harness/harness-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.ts,pages/preset-profile-page.test.tsx,pages/schedule-page.test.tsx,pages/strategy-page.test.tsx
POST   /v1/daemon/presets                                           family=presets              schema=preset-management    web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/presets:validate                                  family=presets              schema=preset-management    web=3  nexus42=0  other=0  files=components/harness/harness-page.test.tsx,lib/nexus/browser-client.ts,pages/dialogs/validate-preset-dialog.test.tsx
POST   /v1/daemon/presets/{param}:reload                            family=presets              schema=preset-management    web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/presets/{param}                                   family=presets              schema=preset-management    web=3  nexus42=0  other=0  files=lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
PATCH  /v1/daemon/presets/{param}                                   family=presets              schema=preset-management    web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/presets/{param}                                   family=presets              schema=preset-management    web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/orchestration/presets                             family=presets              schema=preset-management    web=0  nexus42=0  other=0  files=
GET    /v1/daemon/orchestration/presets/{param}/profile             family=presets              schema=preset-management    web=3  nexus42=0  other=0  files=components/harness/harness-page.test.tsx,lib/nexus/browser-client.ts,pages/preset-profile-page.test.tsx
POST   /v1/daemon/strategies/{param}/states/{param}/patch           family=presets              schema=preset-management    web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/transitions/patch              family=presets              schema=preset-management    web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/states/{param}/prompt/patch    family=presets              schema=preset-management    web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/workflow-ir                    family=presets              schema=preset-management    web=1  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx
GET    /v1/daemon/strategies/{param}/candidate                      family=presets              schema=preset-management    web=5  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,components/canvas/strategy-canvas/applied-states.test.tsx,components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/compose                        family=presets              schema=preset-management    web=3  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/generate                       family=presets              schema=preset-management    web=0  nexus42=0  other=0  files=
POST   /v1/daemon/strategies/{param}/simulate                       family=presets              schema=preset-management    web=4  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/__tests__/strategy-canvas-simulate.test.tsx,lib/canvas/use-simulation-trajectory.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/approve                        family=presets              schema=preset-management    web=2  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/strategies/{param}/apply                          family=presets              schema=preset-management    web=4  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/strategy-canvas/applied-states.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/applied                        family=presets              schema=preset-management    web=6  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,components/canvas/strategy-canvas/applied-states.test.tsx,components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/strategies/{param}/approvals                      family=presets              schema=preset-management    web=4  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/patterns                                          family=patterns             schema=patterns             web=4  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-compose.test.tsx,components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,components/canvas/strategy-canvas/hooks/use-strategy-compose.test.tsx,lib/nexus/browser-client.ts
POST   /v1/daemon/orchestration/schedules                           family=execution            schema=orchestration        web=5  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,lib/canvas/use-strategy-data.test.tsx,lib/nexus/browser-client.ts,pages/schedule-page.test.tsx
GET    /v1/daemon/orchestration/schedules                           family=execution            schema=orchestration        web=0  nexus42=0  other=0  files= (path counted on POST row)
GET    /v1/daemon/orchestration/schedules/{param}                   family=execution            schema=orchestration        web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
PATCH  /v1/daemon/orchestration/schedules/{param}/core-context      family=execution            schema=orchestration        web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/orchestration/schedules/{param}/signal            family=execution            schema=orchestration        web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/sessions                            family=execution            schema=orchestration        web=9  nexus42=0  other=0  files=components/canvas/__tests__/strategy-canvas-no-create-affordance.test.tsx,components/canvas/strategy-canvas/strategy-canvas-inspector-selection.test.tsx,components/developer/hub-cards.test.tsx,components/developer/sessions-page.test.tsx,components/harness/harness-page.test.tsx,lib/canvas/use-strategy-data.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/session-run-view.test.tsx
GET    /v1/daemon/orchestration/sessions/{param}                    family=execution            schema=orchestration        web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/compute/modules                                   family=compute              schema=compute              web=10 nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,components/developer/hub-cards.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/compute/modules/{param}                           family=compute              schema=compute              web=4  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/compute/run                                       family=compute              schema=compute              web=7  nexus42=0  other=0  files=api/compute-runs.test.tsx,components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/compute/run-studio.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/compute/runs                                      family=compute              schema=compute              web=7  nexus42=0  other=0  files=api/compute-runs.test.tsx,components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/compute/run-studio.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/compute/runs/{param}/accept                       family=compute              schema=compute              web=6  nexus42=0  other=0  files=api/compute-runs.test.tsx,components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
POST   /v1/daemon/compute/runs/{param}/discard                      family=compute              schema=compute              web=5  nexus42=0  other=0  files=api/compute-runs.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
DELETE /v1/daemon/compute/runs                                      family=compute              schema=compute              web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/compute/runs/{param}                              family=compute              schema=compute              web=9  nexus42=0  other=0  files=api/compute-runs.test.tsx,components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/compute/run-studio.test.tsx,components/developer/modules-page.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/sessions/{param}/events             family=workflow_observation schema=orchestration        web=2  nexus42=0  other=0  files=lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts
GET    /v1/daemon/orchestration/capabilities                        family=execution            schema=orchestration        web=3  nexus42=0  other=0  files=App.tsx,components/developer/capabilities-page.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/runtime/health                                    family=runtime              schema=runtime              web=8  nexus42=0  other=1  files=components/developer/hub-cards.test.tsx,components/setup/daemon-launch-gate.test.tsx,lib/nexus/adapter-contract.test.ts,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,lib/nexus/desktop-client.test.ts,pages/settings/settings-shell.test.tsx,test/handlers.ts,service-controller.ts
GET    /v1/daemon/runtime/status                                    family=runtime              schema=runtime              web=2  nexus42=0  other=0  files=lib/canvas/use-strategy-data.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/runtime/cert-fingerprint                          family=runtime              schema=runtime              web=5  nexus42=0  other=0  files=components/settings/connect-daemon-form.test.tsx,lib/client-context.test.tsx,lib/nexus/browser-client.test.ts,lib/nexus/browser-client.ts,pages/settings/settings-connection-section.test.tsx
GET    /v1/daemon/daemon/status                                     family=runtime              schema=runtime              web=2  nexus42=0  other=0  files=components/developer/hub-cards.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/health                                 family=host                 schema=agent-host           web=0  nexus42=0  other=0  files=
GET    /v1/daemon/agent-host/providers                              family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/scan                                   family=host                 schema=agent-host           web=12 nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/developer/hub-cards.test.tsx,components/harness/profile-bar.test.tsx,components/layout/daemon-status-bar.test.tsx,components/shell/app-shell.test.tsx,components/shell/profile-switcher.test.tsx,lib/nexus/browser-client.ts,pages/creator-hub-page.test.tsx,pages/settings/settings-agent-section.test.tsx,pages/settings/settings-shell.test.tsx
GET    /v1/daemon/agent-host/sessions                               family=host                 schema=agent-host           web=3  nexus42=0  other=0  files=components/settings/agent-sessions-panel.test.tsx,lib/nexus/browser-client.ts,test/msw-server.ts
GET    /v1/daemon/agent-host/sessions/{param}                       family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/operations/{param}                     family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/sessions                               family=host                 schema=agent-host           web=0  nexus42=0  other=0  files= (path counted on GET row)
DELETE /v1/daemon/agent-host/sessions/{param}                       family=host                 schema=agent-host           web=0  nexus42=0  other=0  files= (path counted on GET row)
POST   /v1/daemon/agent-host/sessions/{param}/operations            family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
POST   /v1/daemon/agent-host/operations/{param}                     family=host                 schema=agent-host           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/agent-host/sessions/{param}/events                family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/agent-host/profile                                family=host                 schema=agent-host           web=7  nexus42=0  other=0  files=api/saved-agent-profile.test.tsx,components/developer/hub-cards.test.tsx,components/harness/harness-page.test.tsx,components/harness/profile-bar.test.tsx,lib/nexus/browser-client.ts,pages/settings/settings-agent-section.test.tsx,test/msw-server.ts
PUT    /v1/daemon/agent-host/profile                                family=host                 schema=agent-host           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/agent-host/config                                 family=host                 schema=agent-host           web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
PUT    /v1/daemon/agent-host/config                                 family=host                 schema=agent-host           web=0  nexus42=0  other=0  files= (path counted on GET row)
GET    /v1/daemon/worlds/{param}/kb/graph                           family=world_kb             schema=canvas/world-kb      web=10 nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/compute-events-canvas.test.tsx,components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,components/canvas/timeline-canvas/__tests__/fork-create-from-timeline-event.test.tsx,components/canvas/timeline-canvas/__tests__/fork-lineage-badge.test.tsx,components/canvas/timeline-canvas/__tests__/moment-projection.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-canvas-error-gate.test.tsx,components/canvas/timeline-canvas/__tests__/timeline-write-boundary.test.tsx,components/compute/run-studio.test.tsx,components/developer/modules-page.test.tsx,pages/chapter-page.test.tsx
POST   /v1/daemon/worlds/{param}/kb/patch-entity                    family=world_kb             schema=canvas/world-kb      web=2  nexus42=0  other=0  files=components/canvas/timeline-canvas/__tests__/cross-surface-event-binding.test.tsx,lib/nexus/browser-client.ts
GET    /v1/daemon/worlds/{param}/kb/candidates                      family=world_kb             schema=canvas/world-kb      web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts
GET    /v1/daemon/core/changes                                      family=world_kb             schema=canvas/world-kb      web=1  nexus42=0  other=0  files=lib/nexus/browser-client.ts

raw=167 total=167
web=411 nexus42=0 other=1
covered=167
```

## Consumers

- **Roots.** `apps/web/src` (`*.ts`, `*.tsx`) is the SPA and covers the desktop shell, which hosts the same bundle. `apps/nexus42/src` (`*.rs`) is the CLI. A cross-check covers `apps/desktop-electron/src`, `apps/design-studio/src` and `packages/**` (`*.ts`, `*.tsx`, `*.rs`, `*.mjs`, `*.js`) so a route consumed outside the SPA is not mistaken for an unconsumed one.
- **A hit** is one `(file, path)` pair: a file that quotes the path counts once for that path, however many times the literal appears. `web=`, `nexus42=` and `other=` are hit counts; `other=` covers the cross-check roots, which include the desktop host's own probe calls.
- **What is not a consumer.** Comment lines (including generated-contract and CHANGELOG prose) are skipped, so a path named only in documentation does not count as a call site. The service's own suites under `apps/nexus-service/tests` exercise routes; they do not consume the contract, so they are excluded.
- **Matching.** A route `{param}` matches exactly one non-empty path segment. A consumer segment written as `:name`, `{name}` or `${expression}` is one segment too, and a `${...}` expression glued to the last segment is a query template rather than a segment. Method, request body and query parameters are not part of the match: a path literal does not carry them.
- **Columns.** `Backing schema` is best-effort: the `schemas/daemon-api/` directory that owns the route family's request and response DTOs, not a per-route file. `Consumers` counts hits from `apps/web/src` (`web`) and `apps/nexus42/src` (`nexus42`); `other` appears only where a cross-check root hits. A row that shares its path with another method prints the evidence on the first row and `—` here.
- **Third-party status.** This repository cannot observe third-party callers, so it is unresolved for every route and is restated on each `retire` row, where the disposition depends on it.

## Inventory

| Method | Path | Backing schema | Consumers | Disposition | Reason |
|---|---|---|---|---|---|
| GET | `/v1/daemon/narrative/worlds` | `worlds` | web 13 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+12) |
| GET | `/v1/daemon/narrative/worlds/{param}` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds` | `worlds` | web 2 | keep | web: `components/layout/sidebar.test.tsx` (+1) |
| DELETE | `/v1/daemon/worlds/{param}` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds/{param}/forks` | `worlds` | web 2 | keep | web: `__tests__/fork-create-from-timeline-event.test.tsx` (+1) |
| POST | `/v1/daemon/worlds/{param}/kb/pack/export` | `worlds` | web 2 | keep | web: `components/pack/pack-panel.test.tsx` (+1) |
| POST | `/v1/daemon/worlds/{param}/kb/pack/import` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/rules` | `worlds` | web 5 | keep | web: `world-rules/rule-form.test.tsx` (+4) |
| POST | `/v1/daemon/worlds/{param}/rules` | `worlds` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| PATCH | `/v1/daemon/worlds/{param}/rules/{param}` | `worlds` | web 3 | keep | web: `world-rules/rule-form.test.tsx` (+2) |
| GET | `/v1/daemon/worlds/{param}/findings` | `worlds` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| GET | `/v1/daemon/timeline/overview` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/timeline/events` | `worlds` | web 7 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+6) |
| POST | `/v1/daemon/worlds/{param}/kb/promote-candidate` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/worlds/{param}/kb/patch-relationship` | `worlds` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/worlds/{param}/kb/key-blocks/{param}/state` | `worlds` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| GET | `/v1/daemon/works` | `works` | web 14 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+13) |
| POST | `/v1/daemon/works` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/pool` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/pool/promote` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool/archive` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/pool/inspiration` | `works` | web 2 | keep | web: `lib/nexus/browser-client.ts` (+1) |
| POST | `/v1/daemon/works/pool/inspiration` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/pool/inspiration/promote` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/pool/inspiration/archive` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/{param}` | `works` | web 7 | keep | web: `__tests__/cross-surface-event-binding.test.tsx` (+6) |
| PATCH | `/v1/daemon/works/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/works/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/works/{param}/inspiration` | `works` | web 2 | keep | web: `lib/nexus/browser-client.ts` (+1) |
| POST | `/v1/daemon/works/{param}/completion-lock/release` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/{param}/reconcile-chapters` | `works` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/works/{param}/chapters` | `works` | web 5 | keep | web: `lib/nexus/browser-client.test.ts` (+4) |
| GET | `/v1/daemon/works/{param}/chapters/{param}` | `works` | web 5 | keep | web: `lib/nexus/browser-client.test.ts` (+4) |
| GET | `/v1/daemon/works/{param}/chapters/{param}/outline` | `works` | web 4 | keep | web: `lib/nexus/adapter-contract.test.ts` (+3) |
| GET | `/v1/daemon/works/{param}/chapters/{param}/body` | `works` | web 5 | keep | web: `lib/nexus/adapter-contract.test.ts` (+4) |
| PATCH | `/v1/daemon/works/{param}/chapters/{param}` | `works` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/{param}/outline` | `works` | web 6 | keep | web: `__tests__/cross-surface-event-binding.test.tsx` (+5) |
| POST | `/v1/daemon/works/{param}/outline/patch` | `works` | web 2 | keep | web: `lib/nexus/adapter-contract.test.ts` (+1) |
| POST | `/v1/daemon/works/{param}/chapters/{param}/patch` | `works` | web 2 | keep | web: `lib/nexus/adapter-contract.test.ts` (+1) |
| POST | `/v1/daemon/works/{param}/timeline/patch` | `works` | web 3 | keep | web: `__tests__/cross-surface-event-binding.test.tsx` (+2) |
| GET | `/v1/daemon/works/{param}/findings` | `actor-knowledge` | web 5 | keep | web: `api/findings-mutation.test.tsx` (+4) |
| POST | `/v1/daemon/works/{param}/findings/from-review` | `actor-knowledge` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/works/{param}/findings` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/works/{param}/findings/{param}` | `actor-knowledge` | web 3 | keep | web: `api/findings-mutation.test.tsx` (+2) |
| PATCH | `/v1/daemon/works/{param}/findings/{param}` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/works/{param}/findings/{param}` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/findings/stale` | `actor-knowledge` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/findings/batch` | `actor-knowledge` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| POST | `/v1/daemon/findings/prune` | `actor-knowledge` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/findings/{param}` | `actor-knowledge` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| GET | `/v1/daemon/reading/progress` | `actor-knowledge` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| PUT | `/v1/daemon/reading/progress` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/reading/progress` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/reading/annotations` | `actor-knowledge` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| POST | `/v1/daemon/reading/annotations` | `actor-knowledge` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| PATCH | `/v1/daemon/reading/annotations/{param}` | `actor-knowledge` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| DELETE | `/v1/daemon/reading/annotations/{param}` | `actor-knowledge` | — | keep | same path as `PATCH`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters` | `characters` | web 3 | keep | web: `developer/characters-page.test.tsx` (+2) |
| POST | `/v1/daemon/characters` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}` | `characters` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| PATCH | `/v1/daemon/characters/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/characters/{param}/archive` | `characters` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/characters/{param}/restore` | `characters` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/characters/{param}/bindings` | `characters` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| GET | `/v1/daemon/characters/{param}/bindings` | `characters` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/characters/{param}/bindings/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/actor-knowledge/view` | `characters` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| POST | `/v1/daemon/actor-knowledge/entries` | `characters` | web 3 | keep | web: `developer/characters-page.test.tsx` (+2) |
| GET | `/v1/daemon/characters/{param}/knowledge` | `characters` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| GET | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| PATCH | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/characters/{param}/knowledge/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators` | `characters` | web 10 | keep | web: `components/access/auth-recovery.test.tsx` (+9) |
| POST | `/v1/daemon/creators` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators/active` | `characters` | web 2 | keep | web: `shell/profile-switcher.test.tsx` (+1) |
| PUT | `/v1/daemon/creators/active` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/creators/{param}` | `characters` | web 2 | keep | web: `shell/profile-switcher.test.tsx` (+1) |
| PATCH | `/v1/daemon/creators/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/creators/{param}` | `characters` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/workspaces` | `workspace` | web 2 | keep | web: `shell/workspace-chips.test.tsx` (+1) |
| POST | `/v1/daemon/workspaces` | `workspace` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/workspace` | `workspace` | web 2 | keep | web: `shell/workspace-chips.test.tsx` (+1) |
| POST | `/v1/daemon/workspace/active` | `workspace` | web 2 | keep | web: `shell/workspace-chips.test.tsx` (+1) |
| POST | `/v1/daemon/characters/{param}/memory/pending-review` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| GET | `/v1/daemon/characters/{param}/memory/pending-review` | `memory` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/characters/{param}/memory/pending-review/count` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| DELETE | `/v1/daemon/characters/{param}/memory/pending-review/{param}` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| POST | `/v1/daemon/characters/{param}/memory/review` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| GET | `/v1/daemon/characters/{param}/memory/fragments` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| POST | `/v1/daemon/characters/{param}/memory/fragments/{param}:promote` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| POST | `/v1/daemon/characters/{param}/soul/reflect` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| POST | `/v1/daemon/characters/{param}/tom` | `memory` | web 2 | keep | web: `developer/characters-page.test.tsx` (+1) |
| GET | `/v1/daemon/characters/{param}/tom` | `memory` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/memory/pending-review` | `memory` | web 5 | keep | web: `api/memory-mutation.test.tsx` (+4) |
| GET | `/v1/daemon/memory/pending-review` | `memory` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/memory/pending-review/count` | `memory` | web 5 | keep | web: `api/memory-mutation.test.tsx` (+4) |
| DELETE | `/v1/daemon/memory/pending-review/{param}` | `memory` | web 5 | keep | web: `api/memory-mutation.test.tsx` (+4) |
| POST | `/v1/daemon/memory/review` | `memory` | web 4 | keep | web: `api/memory-mutation.test.tsx` (+3) |
| GET | `/v1/daemon/memory/fragments` | `memory` | web 6 | keep | web: `api/memory-mutation.test.tsx` (+5) |
| POST | `/v1/daemon/memory/soul/reflect` | `memory` | web 5 | keep | web: `components/memory/soul-section.test.tsx` (+4) |
| POST | `/v1/daemon/inspector/moment` | `common` | web 2 | keep | web: `inspector/moment-directive-form.test.tsx` (+1) |
| POST | `/v1/daemon/moment-directive` | `common` | web 2 | keep | web: `inspector/moment-directive-form.test.tsx` (+1) |
| GET | `/v1/daemon/presets` | `preset-management` | web 7 | keep | web: `components/developer/hub-cards.test.tsx` (+6) |
| POST | `/v1/daemon/presets` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/presets:validate` | `preset-management` | web 3 | keep | web: `components/harness/harness-page.test.tsx` (+2) |
| POST | `/v1/daemon/presets/{param}:reload` | `preset-management` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/presets/{param}` | `preset-management` | web 3 | keep | web: `lib/nexus/adapter-contract.test.ts` (+2) |
| PATCH | `/v1/daemon/presets/{param}` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/presets/{param}` | `preset-management` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/orchestration/presets` | `preset-management` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| GET | `/v1/daemon/orchestration/presets/{param}/profile` | `preset-management` | web 3 | keep | web: `components/harness/harness-page.test.tsx` (+2) |
| POST | `/v1/daemon/strategies/{param}/states/{param}/patch` | `preset-management` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| POST | `/v1/daemon/strategies/{param}/transitions/patch` | `preset-management` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| POST | `/v1/daemon/strategies/{param}/states/{param}/prompt/patch` | `preset-management` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| GET | `/v1/daemon/strategies/{param}/workflow-ir` | `preset-management` | web 1 | keep | web test only: `__tests__/strategy-canvas-compose.test.tsx` |
| GET | `/v1/daemon/strategies/{param}/candidate` | `preset-management` | web 5 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+4) |
| POST | `/v1/daemon/strategies/{param}/compose` | `preset-management` | web 3 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+2) |
| POST | `/v1/daemon/strategies/{param}/generate` | `preset-management` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| POST | `/v1/daemon/strategies/{param}/simulate` | `preset-management` | web 4 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+3) |
| POST | `/v1/daemon/strategies/{param}/approve` | `preset-management` | web 2 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+1) |
| POST | `/v1/daemon/strategies/{param}/apply` | `preset-management` | web 4 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+3) |
| GET | `/v1/daemon/strategies/{param}/applied` | `preset-management` | web 6 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+5) |
| GET | `/v1/daemon/strategies/{param}/approvals` | `preset-management` | web 4 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+3) |
| GET | `/v1/daemon/patterns` | `patterns` | web 4 | keep | web: `__tests__/strategy-canvas-compose.test.tsx` (+3) |
| POST | `/v1/daemon/orchestration/schedules` | `orchestration` | web 5 | keep | web: `__tests__/strategy-canvas-no-create-affordance.test.tsx` (+4) |
| GET | `/v1/daemon/orchestration/schedules` | `orchestration` | — | keep | same path as `POST`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/orchestration/schedules/{param}` | `orchestration` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| PATCH | `/v1/daemon/orchestration/schedules/{param}/core-context` | `orchestration` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/orchestration/schedules/{param}/signal` | `orchestration` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/orchestration/sessions` | `orchestration` | web 9 | keep | web: `__tests__/strategy-canvas-no-create-affordance.test.tsx` (+8) |
| GET | `/v1/daemon/orchestration/sessions/{param}` | `orchestration` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| GET | `/v1/daemon/compute/modules` | `compute` | web 10 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+9) |
| GET | `/v1/daemon/compute/modules/{param}` | `compute` | web 4 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+3) |
| POST | `/v1/daemon/compute/run` | `compute` | web 7 | keep | web: `api/compute-runs.test.tsx` (+6) |
| GET | `/v1/daemon/compute/runs` | `compute` | web 7 | keep | web: `api/compute-runs.test.tsx` (+6) |
| POST | `/v1/daemon/compute/runs/{param}/accept` | `compute` | web 6 | keep | web: `api/compute-runs.test.tsx` (+5) |
| POST | `/v1/daemon/compute/runs/{param}/discard` | `compute` | web 5 | keep | web: `api/compute-runs.test.tsx` (+4) |
| DELETE | `/v1/daemon/compute/runs` | `compute` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/compute/runs/{param}` | `compute` | web 9 | keep | web: `api/compute-runs.test.tsx` (+8) |
| GET | `/v1/daemon/orchestration/sessions/{param}/events` | `orchestration` | web 2 | keep | web: `lib/nexus/browser-client.test.ts` (+1) |
| GET | `/v1/daemon/orchestration/capabilities` | `orchestration` | web 3 | keep | web: `App.tsx` (+2) |
| GET | `/v1/daemon/runtime/health` | `runtime` | web 8 · other 1 | keep | web: `components/developer/hub-cards.test.tsx` (+8) |
| GET | `/v1/daemon/runtime/status` | `runtime` | web 2 | keep | web: `lib/canvas/use-strategy-data.test.tsx` (+1) |
| GET | `/v1/daemon/runtime/cert-fingerprint` | `runtime` | web 5 | keep | web: `settings/connect-daemon-form.test.tsx` (+4) |
| GET | `/v1/daemon/daemon/status` | `runtime` | web 2 | keep | web: `components/developer/hub-cards.test.tsx` (+1) |
| GET | `/v1/daemon/agent-host/health` | `agent-host` | — | retire | zero first-party hits under `apps/web/src`, `apps/nexus42/src` and the cross-check roots; third-party status unresolved |
| GET | `/v1/daemon/agent-host/providers` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/scan` | `agent-host` | web 12 | keep | web: `__tests__/compute-events-canvas.test.tsx` (+11) |
| GET | `/v1/daemon/agent-host/sessions` | `agent-host` | web 3 | keep | web: `settings/agent-sessions-panel.test.tsx` (+2) |
| GET | `/v1/daemon/agent-host/sessions/{param}` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/agent-host/operations/{param}` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/sessions` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| DELETE | `/v1/daemon/agent-host/sessions/{param}` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| POST | `/v1/daemon/agent-host/sessions/{param}/operations` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| POST | `/v1/daemon/agent-host/operations/{param}` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/agent-host/sessions/{param}/events` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/agent-host/profile` | `agent-host` | web 7 | keep | web: `api/saved-agent-profile.test.tsx` (+6) |
| PUT | `/v1/daemon/agent-host/profile` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/agent-host/config` | `agent-host` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| PUT | `/v1/daemon/agent-host/config` | `agent-host` | — | keep | same path as `GET`; consumer evidence is recorded on that row |
| GET | `/v1/daemon/worlds/{param}/kb/graph` | `canvas/world-kb` | web 10 | keep | web test only: `__tests__/compute-events-canvas.test.tsx` (+9) |
| POST | `/v1/daemon/worlds/{param}/kb/patch-entity` | `canvas/world-kb` | web 2 | keep | web: `__tests__/cross-surface-event-binding.test.tsx` (+1) |
| GET | `/v1/daemon/worlds/{param}/kb/candidates` | `canvas/world-kb` | web 1 | keep | web: `lib/nexus/browser-client.ts` |
| GET | `/v1/daemon/core/changes` | `canvas/world-kb` | web 1 | keep | web: `lib/nexus/browser-client.ts` |

## Dispositions summary

- `keep` — 164 rows
- `retire` — 3 rows
- `unknown` — 0 rows
- total — 167 rows

`retire` requires zero first-party hits and an unresolved third-party status; all three rows meet the first condition and restate the second:

- `GET /v1/daemon/orchestration/presets` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.
- `POST /v1/daemon/strategies/{param}/generate` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.
- `GET /v1/daemon/agent-host/health` — no first-party hit in `apps/web/src` or `apps/nexus42/src`, and none under the cross-check roots.

`unknown` has no rows: every route is decided by a hit or by the absence of one in all scanned roots. A `keep` row whose only hits are web tests is marked `web test only`; it names a call path that ships but whose consumer code is a test double, so its retirement would break the suite rather than a user-facing flow.

39 rows share a path with another method. Their disposition is the path's disposition, because a consumer literal identifies a path and not an HTTP method.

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
- `schemas/daemon-api/<family>/` — the DTOs behind each route family.
- `tooling/check-docs-specs.py` — the corpus guard that reads this page.

## Change obligations

- **Route change.** Adding, removing or renaming a route reruns the command and updates the affected row, its disposition, and every total in `## Current state` and `## Dispositions summary` in the same change.
- **Consumer change.** Gaining the first call site moves a row from `retire` or `unknown` to `keep`; losing the last one moves it the other way. The reason names the file, so the row is checkable without the table's counts.
- **Schema move.** Moving a `schemas/daemon-api/` family directory updates the family mapping inside the command and the `Backing schema` column together.
- **Row shape.** A new column or a new scanned root changes the command first; the table follows the command's output, never the reverse.
