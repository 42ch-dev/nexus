---
title: Spec anchors name symbols, not line numbers
category: best-practices
track: knowledge
last_updated: 2026-12-07
created: 2026-11-15
date: 2026-11-15
status: active
problem_type: best_practice
module: specs and review evidence
severity: medium
symptoms:
  - "a spec or review claim points at a line that moved, or at a symbol that does not perform the claimed behavior"
  - "a descriptor-shaped payload is mistaken for the authoritative run descriptor"
root_cause: "Anchors and field names are treated as proof without reading the consumer contract that gives them meaning."
resolution_type: workflow_improvement
---

# Spec anchors name symbols, not line numbers

**Problem.** A spec sentence that says "`apply.rs:557` compares the identity" is load-bearing prose attached to a
fragile index. Any insertion above the line, any reformat, and the citation points at a different statement while
the sentence still reads as proven. In one iteration this happened twice: a `path:line` table was written, an
unrelated fix commit moved eight of its references, and a QC seat had to reconstruct the correct mapping from the
diff before the section could be trusted again.

**Pattern.** Make the **symbol** authoritative and the line a convenience:

```markdown
**Anchors.** Every reference below names the file and the item that decides the claim — function, match arm,
struct field or table row — and that name is authoritative; a `:line` only locates the item in the current tree,
so formatting may move it while the claim stays with the name.
```

Then write `resolve_applied_document` (`applied_documents.rs`), not `applied_documents.rs:41`. Keep a `:line` only
where a reader genuinely benefits from jumping, and never in a sentence whose truth depends on *that* line.

**Where this is hardest.** Tables. A verification table wants a per-row anchor, and the row's meaning is often
"this exact expression writes `applied: None`". The compromise that held: name the expression and the enclosing
function in the row, cite the line as a locator, and state the convention once at the top of the section.

**The trap underneath.** A line number is a proxy for "I read this". When the code moves, the number silently
becomes a proxy for "someone read this once". If a claim cannot be re-verified from the symbol alone, the claim is
too weak to survive a refactor — rewrite it around the behaviour, not the location.

**Related failure.** The same iteration produced a citation to a test that "proves" a persisted field is `None`
when the test only asserts the descriptor exists. A reader who trusts the anchor never learns the field was never
checked. Symbol-level naming makes that kind of overreach visible: if you cannot name the assertion, you do not
have one.

**A descriptor-shaped payload is not necessarily the run descriptor.** The owner schedule payload sets
`applied: None`, but schedule admission reads only `work_id`, `input`, `agent_bindings`, and `source`; it resolves
apply identity itself and freezes the authoritative value into the run descriptor later. When a field is `None`,
name the consumer that would read it and the component that supplies the real value. A test that checks only the
payload cannot prove run identity.

## The failure the symbol name does not catch

Naming a symbol fixes drift, and it does not fix meaning. A sweep that replaces every `path:line` with a
symbol name can leave every citation wrong in the same new way: the symbol exists, it is in the right
file, and it does not do what the sentence says. One iteration rewrote 131 anchors this way and
produced **four QC rounds of exactly this class**:

| Sentence claimed | Symbol cited | What the symbol actually does |
|---|---|---|
| promotion clears binding provenance | `review_character_memory` | bulk review of the review queue; no promotion check at all |
| fragment promotion is a §7.0.4 no-op | `CoreService::promote_character_fragment` | refuses an already-shared fragment as a conflict; the no-op lives one layer down in the provider |
| refusals happen "before any provider call" | the same method | it *reads* the record through the provider first, then refuses before the *promotion* call |
| E10 consumes `LongTermMemory` | `stage0.rs` | holds `Vec<RetainedRecord>`; the only mention of `LongTermMemory` is a comment denying its use |

None of those would have been caught by a link checker, a lint, or a reviewer scanning for line numbers.
They are caught by one question, asked per anchor: **does this symbol perform the behaviour the sentence
attributes to it, or does it merely live nearby?**

That question has a cost the line-number sweep does not: it means reading the function body, not just
locating the name. Budget for it. The cheap version of the sweep produces citations that look verified —
which is worse than an obviously stale line number, because a stale number invites a check and a
plausible symbol name does not.

**Corollary for behavior that changed.** When the code changed under an old sentence, the sentence is
usually wrong too, and replacing only its anchor preserves the wrong claim. If the ADR says a command
bypasses the service layer and the command has since become a typed client, the citation is not the
defect — the sentence is. Fix the claim, then anchor it.
