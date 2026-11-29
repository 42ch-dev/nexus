---
module: crates/nexus-preset
date: 2026-11-29
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - "Reading a file that a path-based check just approved inside a sandboxed directory (bundle assets, templates, uploads)"
  - "Deciding how much containment a platform can actually prove, and what to do where it cannot"
  - "Reviewing a reader that re-canonicalises a path after opening it"
tags:
  - filesystem
  - toctou
  - confinement
  - openat2
  - descriptor
  - cross-platform
---

# Pin the directory, prove containment on the descriptor

**Track**: Knowledge (distilled from the preset-bundle asset hardening, I-000388). The shipped implementation is `crates/nexus-preset/src/bundle_root.rs`. The spec governs the *validation* side of this boundary, and the code splits it across two checks: `validate_assets_in_bundle` performs the existence check **and** the symlink-escape check (`check_symlink_escapes`, `crates/nexus-preset/src/validation.rs:272,280`), while `validate_path_safety` only rejects traversal-shaped paths (no symlink resolution). Read `docs/specs/orchestration/orchestration-engine.md` §7.6.1 with that in mind — its third bullet credits `validate_path_safety` with the symlink case, which the code does not do. This document covers the *read* side: how a platform can prove the bytes came from the directory that was validated, which no spec states.

## Context

A reader validates an asset path (exists? inside the root? symlink escape?) and then opens the same path to read bytes. Between the two calls a local writer can replace a component, so the bytes read are not the bytes validated. Canonicalising again after the read does not close it: the attacker restores the safe target before the second check, and the check passes over bytes that were never verified.

Two more traps appear in the same area:

- Opening a FIFO blocks in `open(2)` before any check runs, so a bundle author can hang an import without racing anything.
- Canonicalising the *root path* on every read re-resolves the root itself; if that path is redirected between two reads, the boundary moves with it.

## Guidance

**Open once, decide on the descriptor, read from that descriptor.** The rule that closes the window is: the object you verified is the object you read from.

1. Open with `O_RDONLY | O_NONBLOCK | O_CLOEXEC`. `O_NONBLOCK` is what stops a FIFO substitution from hanging the open; do not use `O_NOFOLLOW` on the asset itself if in-bundle symlinks are legal for the format.
2. `fstat` the descriptor and refuse anything that is not a regular file, by name, before reading a byte.
3. Ask the platform to prove containment, in this order of strength:
   - **Linux**: `openat2(root_fd, relative, …, RESOLVE_BENEATH)` — the kernel refuses any resolution that leaves the directory subtree. `RESOLVE_BENEATH` still follows symlinks whose targets stay inside (which is what a bundle validator usually allows); `RESOLVE_NO_SYMLINKS` would refuse in-bundle links too.
   - **macOS**: no `openat2`. Walk up from the asset's containing directory with `openat(dir_fd, "..", O_SEARCH | O_CLOEXEC)` and compare each ancestor's `(st_dev, st_ino)` with the root descriptor's; when they meet, the object is inside. Tie the leaf back to the proven directory by reopening it `O_NOFOLLOW` and comparing inodes. `F_GETPATH` may supply the start location but must never be the verdict — it is a name query.
   - **Windows**: there is no parent-link primitive (`GetFileInformationByHandle` gives identity, not ancestry; `NtCreateFile` with `RootDirectory` resolves `..` and reparse points normally). `GetFinalPathNameByHandleW` is a name comparison: it catches a plain rename or a replaced path, not a mount/junction redirection. State that as a recorded boundary; do not claim more.
   - **Anything else**: fail closed with a named "cannot verify confinement on this platform".
4. Pin the root once per load: open the root directory as a handle (`O_PATH|O_DIRECTORY` on Linux, `O_SEARCH|O_CLOEXEC` on macOS, a backup-semantics handle on Windows) and resolve every asset relative to it. A later path-level redirection then cannot move the boundary.
5. Keep the real I/O error. Do not rewrite `EACCES`/`ELOOP`/`ENOENT` from the open into a "symlink escape" diagnostic; reserve that text for a descriptor genuinely outside the root.

## Platform facts worth not re-learning

- **`openat(file_fd, "..")` is `ENOTDIR` on Darwin.** A file descriptor has no parent link; the walk must start at the containing *directory* (locate it with `F_GETPATH`, then prove it by identity).
- **`O_SEARCH` exists on Darwin through `libc`** as `O_EXEC | O_DIRECTORY` (`0o10004000000`), even though `fcntl.h` has no macro; the kernel accepts it and `openat`/`F_GETPATH` work on that descriptor. A plain `O_RDONLY|O_DIRECTORY` needs read permission, so a search-only (`0111`) bundle root fails without it. On Linux the equivalent is `O_PATH`.
- **`RESOLVE_BENEATH | RESOLVE_IN_ROOT` is `EINVAL`** — the scoping flags are mutually exclusive — and `BENEATH` alone refuses absolute symlink targets with `EXDEV`. If the format allows absolute in-bundle links, route `EXDEV` to the descriptor-path fallback instead of tightening the validator.
- **`st_nlink == 2` is not "alive" for a directory**: Darwin keeps two for a directory removed while open (only files drop to 0). To detect a removed root, re-stat the recorded path and compare `(st_dev, st_ino)` with the descriptor.
- **`/proc/self/fd` is not always mounted** (containers, sandboxes). Use it as a fallback, not as the primary proof, and keep a `NOSYS` path for pre-5.6 kernels.

## Proof set

One test per shape, because each fails differently:

    1. in-bundle relative symlink → accepted (and the read returns the target's bytes)
    2. absolute in-bundle target → accepted on every arm
    3. escaping symlink → refused with the escape diagnostic
    4. FIFO (inside or outside) → refused without blocking, under an explicit timeout
    5. search-only root (`0111`) → import succeeds
    6. bundle path renamed away and replaced by a symlink to different bytes → the read still returns the original bundle's bytes
    7. root removed after open → refused by name

Negative controls that must red when the mechanism is reverted: a path-based check makes the FIFO test time out; a check-then-open read hashes bytes from outside the bundle.

**Windows is narrower than the rest of that set, and item 6 is not one of its outcomes.** Its arm opens the recorded pathname and compares final names, so a foreign target is refused (item 3) and a replaced bundle path is refused rather than followed — but unlike Linux and macOS it cannot keep reading the *original* bundle after the path is redirected, so it does not satisfy item 6. A junction or mount redirection, and a rename timed against its two lookups, are outside what the name comparison can decide. Treat the Windows row as "a foreign target and a replaced path are refused", never as "confinement is proven".

## Pitfalls

- **Comparing names and calling it containment.** A prefix match on two descriptor paths read at different instants is a best-effort check; say so where it is the only option.
- **Re-canonicalising after the read** instead of before, or as a second gate — the restore race defeats it.
- **Treating a file descriptor as a parent chain.** Files have no `..`; only directories do.
- **Re-resolving the root path per read** — pin it once, so a redirect cannot select a new boundary between two assets.
- **Widening the validator to make the reader simpler.** If the reader cannot express a shape, either fall back to a weaker-but-stated check or tighten the format; never silently accept.
- **Claiming a platform guarantee you cannot test.** Compiled-only arms are a stated residual, not evidence.
