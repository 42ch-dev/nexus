//! Moment-scoped context assembly — aggregates from all local domains.
//!
//! The [`MomentAssembly`] pulls context from three domain sources:
//!
//! 1. **Creator Memory** (`nexus-creator-memory`): SOUL sections, long-term memories,
//!    fragment keywords (via [`Stage0Assembly`]).
//! 2. **Narrative** (`nexus-narrative`): world state, timeline position, event snapshot
//!    (via [`NarrativeGateway`](nexus_narrative::NarrativeGateway)).
//! 3. **Knowledge Base** (`nexus-kb`): World-scoped KB assets / key blocks
//!    (via [`KbStore`](nexus_knowledge::world_kb::KbStore)).
//!
//! # Entity scope model (§4)
//!
//! `nexus-moment-context-assembly` owns the **Moment** scope — the per-interaction
//! context window assembled from all domain sources for a single ACP session turn.
//!
//! # Async
//!
//! Domain store queries are async. Callers must provide concrete implementations
//! of the store traits. The crate provides no default runtime or storage backend.

use crate::directive::{
    ActiveDirective, DirectiveDepth, DirectiveStore, MomentDirectiveStatus, NoDirectiveStore,
};
use crate::generation::GenerationStage;
use crate::slots::{self, SlotMapEntry};
use crate::stage0::{Stage0Assembly, STAGE0_PERSONALITY_END, STAGE0_PERSONALITY_START};
use crate::world_context::CharacterViewInput;
use nexus_contracts::BlockType;
use nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord;
use nexus_knowledge::world_kb::{KbQuery, KbStore};
use nexus_narrative::NarrativeGateway;
use nexus_spoke_adapter::adapter::activation::{
    apply_activation_with_hops, apply_activation_with_hops_and_exclusions, ActivationBudget,
    HopConfig, HopEdge,
};
use nexus_spoke_adapter::{
    select_assemble_survivors, AssembleCapabilities, AssembleExclusionPair,
    AssembleExclusionPairEntryId, KnowledgeEntryForAssemble,
};
use std::collections::HashSet;

/// Section heading for World State in assembled context.
const WORLD_STATE_HEADING: &str = "## World State";

/// Section heading for Timeline in assembled context.
const TIMELINE_HEADING: &str = "## Timeline";

/// Section heading for World Knowledge Base in assembled context.
const WORLD_KB_HEADING: &str = "## World Knowledge Base";

/// Section heading for the reserved Moment Directive slot (V1.150 P0 —
/// spec §2 / Q1 provisional lock). Placed between `## Timeline` and
/// `## World Knowledge Base`. P0 reserves the position but never renders it
/// (no directive active); P1 fills the slot.
const MOMENT_DIRECTIVE_HEADING: &str = "## Moment Directive";

/// P2 Character mind headings (empty rows; P3/P4 fill the same slots).
const CHARACTER_SOUL_HEADING: &str = "## Character SOUL";
const CHARACTER_MEMORY_HEADING: &str = "## Character Memory";
const CHARACTER_TOM_L1_HEADING: &str = "## Character ToM — L1";
const CHARACTER_TOM_L2_HEADING: &str = "## Character ToM — L2";

/// P3/P4 Character SOUL/Memory/ToM projection into the four fixed mind slots.
///
/// Immutable once built: [`Self::new`] applies fixed deterministic bounds
/// (UTF-8-safe truncation + entry cap) so the projected slots are stable and
/// bounded when rendered. `None`/empty keep the P2 empty-heading bytes
/// identical (missing optional memory/ToM is an honest empty section).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CharacterMindInput {
    /// SOUL.md text for the executing Character, bounded and truncated.
    pub soul: Option<String>,
    /// Memory lines for the admitted scope, bounded and caller-ordered.
    pub memory: Vec<String>,
    /// L1 self-belief lines for the executing Character, bounded and in the
    /// Task 2 service's deterministic keyset order (v1.184 P4).
    pub tom_l1: Vec<String>,
    /// L2 lines: the executing Character's recorded model of other
    /// Characters, bounded and in the same keyset order (v1.184 P4).
    pub tom_l2: Vec<String>,
}

/// Max Unicode scalar chars for the projected SOUL slot (4 KiB).
pub const CHARACTER_MIND_MAX_SOUL_CHARS: usize = 4096;
/// Max memory lines projected into the `## Character Memory` slot.
pub const CHARACTER_MIND_MAX_MEMORY_ENTRIES: usize = 20;
/// Max Unicode scalar chars per projected memory line.
pub const CHARACTER_MIND_MAX_ENTRY_CHARS: usize = 280;
/// Max L1/L2 `ToM` lines projected into each `## Character ToM` slot.
const CHARACTER_MIND_MAX_TOM_ENTRIES: usize = 20;
/// Max Unicode scalar chars per projected `ToM` line.
const CHARACTER_MIND_MAX_TOM_CHARS: usize = 280;

impl CharacterMindInput {
    /// Build a bounded, deterministic mind input.
    #[must_use]
    pub fn new(soul: Option<String>, memory: Vec<String>) -> Self {
        let soul = soul.map(|s| truncate_chars(&s, CHARACTER_MIND_MAX_SOUL_CHARS));
        let memory: Vec<String> = memory
            .into_iter()
            .take(CHARACTER_MIND_MAX_MEMORY_ENTRIES)
            .map(|line| truncate_chars(&line, CHARACTER_MIND_MAX_ENTRY_CHARS))
            .collect();
        Self {
            soul,
            memory,
            tom_l1: Vec::new(),
            tom_l2: Vec::new(),
        }
    }

    /// Attach bounded, deterministic L1/L2 `ToM` lines (v1.184 P4).
    ///
    /// L1 is projected before L2 by construction: the caller passes the
    /// already keyset-ordered `(order, carrier_entry_id, row_ordinal)` split;
    /// this builder only caps and truncates. Empty vecs keep the P2/P3
    /// empty-heading bytes identical (honest empty sections).
    #[must_use]
    pub fn with_tom(mut self, tom_l1: Vec<String>, tom_l2: Vec<String>) -> Self {
        self.tom_l1 = tom_l1
            .into_iter()
            .take(CHARACTER_MIND_MAX_TOM_ENTRIES)
            .map(|line| truncate_chars(&line, CHARACTER_MIND_MAX_TOM_CHARS))
            .collect();
        self.tom_l2 = tom_l2
            .into_iter()
            .take(CHARACTER_MIND_MAX_TOM_ENTRIES)
            .map(|line| truncate_chars(&line, CHARACTER_MIND_MAX_TOM_CHARS))
            .collect();
        self
    }

    /// Whether neither slot carries content (used by tests to assert the
    /// legacy/honest-empty path).
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.soul.as_deref().is_none_or(str::is_empty)
            && self.memory.is_empty()
            && self.tom_l1.is_empty()
            && self.tom_l2.is_empty()
    }
}

/// Truncate `text` to at most `max_chars` Unicode scalar chars.
///
/// Counts scalar characters (never bytes) and, when truncating, reserves one
/// scalar for the `…` marker so the total is exactly `max_chars` — the bound
/// is a character cap, not a byte cap, and is UTF-8 safe (never splits a
/// multi-byte code point).
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut s: String = text.chars().take(keep).collect();
    s.push('…');
    s
}

/// Actor discriminant for internal MCA context. Authorization is caller-owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MomentActorKind {
    /// Explicit Creator actor (no Character mind headings).
    Creator,
    /// Character actor: bounded view + four fixed empty mind headings.
    Character,
}

/// Internal Actor context carried into [`assemble_moment`].
///
/// MCA does not authorize; the daemon admission service must populate this.
///
/// # ActorView-only snapshot (HARD, v1.191 P1 T11 — durable §4.2)
///
/// Every Actor context carries its admitted snapshot, and there is no
/// constructor for an Actor without one: "missing/incomplete snapshot" is not
/// representable, so an Actor-bearing assembly can never fall back to a
/// World-wide `KbStore` query. An empty snapshot means "this actor sees
/// nothing" (fail-closed, empty World-KB section) — never "read the World
/// instead". A Character's snapshot is the rows of its World + Character +
/// binding containers its holder is admitted to; a Creator's is the same
/// selection over the owned containers.
#[derive(Debug, Clone)]
pub struct MomentActorContext {
    /// Admitted actor kind.
    pub kind: MomentActorKind,
    /// The admitted `ActorView` snapshot: the complete filtered rows this actor
    /// may see (Character-global shared rows included, other holders' private
    /// rows excluded).
    pub character_view: CharacterViewInput,
    /// P3 SOUL/Memory projection for [`MomentActorKind::Character`]. `None`
    /// means no projection (the P2 empty-heading bytes). Ignored for Creator.
    pub character_mind: Option<CharacterMindInput>,
}

impl MomentActorContext {
    /// Character actor with a bounded admitted view (may be empty rows).
    #[must_use]
    pub fn character(view: CharacterViewInput) -> Self {
        Self::character_with_mind(view, CharacterMindInput::default())
    }

    /// Character actor with a bounded admitted SOUL/Memory projection.
    #[must_use]
    pub const fn character_with_mind(view: CharacterViewInput, mind: CharacterMindInput) -> Self {
        Self {
            kind: MomentActorKind::Character,
            character_view: view,
            character_mind: Some(mind),
        }
    }

    /// Creator actor consuming its admitted `ActorView` snapshot.
    #[must_use]
    pub const fn creator_with_view(view: CharacterViewInput) -> Self {
        Self {
            kind: MomentActorKind::Creator,
            character_view: view,
            character_mind: None,
        }
    }

    const fn is_character(&self) -> bool {
        matches!(self.kind, MomentActorKind::Character)
    }
}

/// Parameters for a single moment context assembly request.
///
/// All IDs are strings for now (matching current domain APIs).
/// Fields left as `None` indicate that domain source should be skipped.
#[derive(Debug, Clone)]
pub struct MomentRequest {
    /// World ID to pull narrative state and KB assets for.
    pub world_id: Option<String>,
    /// Work ID for the work-bound moment (V1.150 P1): scope resolution of the
    /// Moment Directive (spec §3.2) and the chapter-advance TTL signal
    /// (spec §3.3) are keyed on it. Optional — the observation path may
    /// assemble a raw world without a Work.
    pub work_id: Option<String>,
    /// Creator ID owning the moment (V1.150 P1): directives are
    /// creator-scoped; `None` means no directive can be in scope.
    pub creator_id: Option<String>,
    /// Branch ID within the world (optional, for fork-specific context).
    pub branch_id: Option<String>,
    /// Event ID to focus context around (optional).
    pub event_id: Option<String>,
    /// Stage-0 assembly inputs (SOUL, memories, fragments, prompt).
    pub stage0: Stage0Assembly,
    /// Cross-domain token budget (approximate chars/4 heuristic).
    /// When set, applies truncation to domain sections after Stage-0 personality.
    /// Personality section inside Stage-0 is never truncated.
    pub max_tokens: Option<usize>,
    /// KB query: maximum number of key blocks to return.
    pub kb_limit: Option<usize>,
    /// KB query: text search filter (case-insensitive substring).
    pub kb_text_search: Option<String>,
    /// KB query: filter by block type.
    pub kb_block_type: Option<BlockType>,
    /// Enable lore activation filtering on `WorldKB` entries (V1.146 P4 T2,
    /// default-on since V1.149 P0 T2).
    ///
    /// When `true`, the activation pass runs after the `WorldKB` fetch,
    /// calling `apply_activation` to filter/inspect entries by their
    /// `modules.activation` fire-conditions.
    /// Default `true` — activation is the shipped product behavior; `false`
    /// restores V1.146 flag-off semantics (all entries returned unchanged).
    pub activation_enabled: bool,
    /// Preloaded confirmed relation edges of the world for relation-hop
    /// expansion (V1.149 P1, spec §5). `None` ⇒ activation-only pass
    /// (P0 behavior); `Some(..)` ⇒ `apply_activation_with_hops` — primary-
    /// fired / `constant` entries BFS-expand up to 2 graph hops within the
    /// hop token budget, and graph-adjacent entries join `matched` without
    /// re-firing keyword activation.
    ///
    /// Edges are loaded by the CLI/wire layer via
    /// `NexusAdapter::list_hop_edges_for_world` (the `RelationPort` gap:
    /// spoke's port is get/put only); MCA itself never walks relations.
    pub hop_edges: Option<Vec<HopEdge>>,
    /// Caller-provided cap on the hop token budget (chars/4, spec Q1).
    /// When `max_tokens` is set, the effective budget is the cross-domain
    /// remainder after personality (never truncated) + `world_state` +
    /// `timeline` reservations, bounded by this cap; when `max_tokens` is
    /// absent, only this cap applies (`None` ⇒ depth + cycle only).
    /// See [`hop_budget_tokens`].
    pub hop_max_tokens: Option<usize>,
    /// Generation type for spec §4 slot gating (V1.150 P2, DF-75 — guide
    /// `mca-section-audit.md` Q4 lock).
    ///
    /// `None` (the default) is treated as [`GenerationStage::Unspecified`] —
    /// every slot fills, which is current behavior and the neutral golden /
    /// direct-CLI / inspector path (AC-I1b). `run_intent` is **derivable**
    /// from the stage (creator-workflow §3.1) — there is deliberately no
    /// separate field. Wired from the CLI `assemble-moment --stage` flag;
    /// the preset runner / schedule path threads the executing stage when it
    /// drives assembly (see `guides/generation-trigger-wiring.md`).
    pub generation_stage: Option<GenerationStage>,
    /// Optional admitted Actor context (v1.184 P2). `None` is exact legacy.
    pub actor: Option<MomentActorContext>,
    /// Optional exact `(entry_id, revision)` pairs already injected in prior
    /// turns (`spoke-assemble-exclusion`). Matched candidates are omitted from
    /// this turn's rendered World-KB output; stale revisions re-enter cleanly.
    pub exclude_injected: Option<Vec<AssembleExclusionPair>>,
}

impl MomentRequest {
    /// Create a minimal request with only Stage-0 inputs.
    #[must_use]
    pub const fn new(stage0: Stage0Assembly) -> Self {
        Self {
            world_id: None,
            work_id: None,
            creator_id: None,
            branch_id: None,
            event_id: None,
            stage0,
            max_tokens: None,
            kb_limit: None,
            kb_text_search: None,
            kb_block_type: None,
            activation_enabled: true,
            hop_edges: None,
            hop_max_tokens: None,
            generation_stage: None,
            actor: None,
            exclude_injected: None,
        }
    }

    /// Set the world context (world ID, optional branch, optional event).
    #[must_use]
    pub fn with_world(mut self, world_id: impl Into<String>) -> Self {
        self.world_id = Some(world_id.into());
        self
    }

    /// Set the work ID for the work-bound moment (V1.150 P1 — Moment
    /// Directive scope resolution + chapter-advance TTL).
    #[must_use]
    pub fn with_work(mut self, work_id: impl Into<String>) -> Self {
        self.work_id = Some(work_id.into());
        self
    }

    /// Set the owning creator ID (V1.150 P1 — Moment Directives are
    /// creator-scoped; `None` ⇒ no directive can be in scope).
    #[must_use]
    pub fn with_creator(mut self, creator_id: impl Into<String>) -> Self {
        self.creator_id = Some(creator_id.into());
        self
    }

    /// Set the branch ID within the world.
    #[must_use]
    pub fn with_branch(mut self, branch_id: impl Into<String>) -> Self {
        self.branch_id = Some(branch_id.into());
        self
    }

    /// Set the focused event ID.
    #[must_use]
    pub fn with_event(mut self, event_id: impl Into<String>) -> Self {
        self.event_id = Some(event_id.into());
        self
    }

    /// Set cross-domain token budget.
    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: usize) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Set KB result limit.
    #[must_use]
    pub const fn with_kb_limit(mut self, limit: usize) -> Self {
        self.kb_limit = Some(limit);
        self
    }

    /// Set KB text search filter.
    #[must_use]
    pub fn with_kb_text_search(mut self, text: impl Into<String>) -> Self {
        self.kb_text_search = Some(text.into());
        self
    }

    /// Set KB block type filter.
    #[must_use]
    pub const fn with_kb_block_type(mut self, block_type: BlockType) -> Self {
        self.kb_block_type = Some(block_type);
        self
    }

    /// Enable lore activation filtering (V1.146 P4 T2).
    #[must_use]
    pub const fn with_activation_enabled(mut self, enabled: bool) -> Self {
        self.activation_enabled = enabled;
        self
    }

    /// Provide preloaded relation-hop edges (V1.149 P1, spec §5). `None`
    /// (the default) keeps the activation-only P0 behavior.
    #[must_use]
    pub fn with_hop_edges(mut self, edges: Vec<HopEdge>) -> Self {
        self.hop_edges = Some(edges);
        self
    }

    /// Cap the hop token budget (chars/4, spec Q1). See [`hop_budget_tokens`]
    /// for how the cap combines with `max_tokens`.
    #[must_use]
    pub const fn with_hop_max_tokens(mut self, cap: usize) -> Self {
        self.hop_max_tokens = Some(cap);
        self
    }

    /// Set the generation stage for spec §4 slot gating (V1.150 P2).
    ///
    /// `None` (the default — don't call this) keeps every slot on
    /// ([`GenerationStage::Unspecified`]).
    #[must_use]
    pub const fn with_generation_stage(mut self, stage: GenerationStage) -> Self {
        self.generation_stage = Some(stage);
        self
    }

    /// Attach admitted Actor context (Character or Creator).
    #[must_use]
    pub fn with_actor(mut self, actor: MomentActorContext) -> Self {
        self.actor = Some(actor);
        self
    }

    /// Exclude exact `(entry_id, revision)` pairs already injected in prior turns.
    #[must_use]
    pub fn with_exclude_injected(mut self, exclude_injected: Vec<AssembleExclusionPair>) -> Self {
        self.exclude_injected = Some(exclude_injected);
        self
    }
}

/// Assembled context from all domain sources for a single moment.
///
/// Each field is `Some(...)` if that domain source was queried successfully,
/// or `None` if it was skipped, failed, or returned no data.
#[derive(Debug, Clone, Default)]
pub struct MomentContext {
    /// Stage-0 context (always present — SOUL, memories, fragments, prompt).
    pub stage0_context: String,
    /// Narrative world state (if a `world_id` was provided and found).
    pub world_state: Option<String>,
    /// Timeline summary text (if available).
    pub timeline: Option<String>,
    /// World KB summary text (key blocks for the world).
    pub world_kb: Option<String>,
    /// Moment Directive slot (V1.150 P0 reserved — V1.150 P1 fills it): the
    /// `## Moment Directive` top-level section within the directive region
    /// (above lore, below system/personality). `None` means no directive is
    /// active and the section is never rendered — the neutral-only
    /// byte-equivalence anchor (AC-I1b).
    pub moment_directive: Option<String>,
    /// Placement of the directive section within the directive region
    /// (V1.150 P1). Defaults to [`DirectiveDepth::Tail`] — P0's reserved
    /// position between `## Timeline` and `## World Knowledge Base` — so
    /// contexts that set only the body keep the P0 layout.
    pub moment_directive_depth: DirectiveDepth,
    /// Per-entry activation trace (populated when `activation_enabled` is true).
    /// V1.146 P4 T3: exposed for inspector packet emission.
    pub activation_trace:
        Option<Vec<nexus_spoke_adapter::adapter::activation::ActivationTraceEntry>>,
    /// Slot map (V1.151 P0, DF-76 spec §2 H2): every accepted entry that
    /// survived the generation-stage gate mapped to its slot id — captured
    /// **post stage-gate** so the map reflects what actually rendered.
    /// `None` when no slot routing ran (no World-KB, activation off, or all
    /// entries gated off). A synthetic
    /// `{ entry_id: <directive_id>, slot: "moment.directive" }` entry is
    /// appended when a directive injected this assembly.
    pub slot_map: Option<Vec<SlotMapEntry>>,
    /// Activation token-budget accounting (spec §2 H3): chars/4 estimates
    /// for primary matches vs. relation hops + cap/remaining. `Some` whenever
    /// activation ran; `None` when activation is disabled. Additive — never
    /// part of `to_full_context()` (AC-I6).
    pub activation_budget: Option<ActivationBudget>,
    /// Status-only Moment Directive metadata for the inspector packet (spec
    /// §2 H6) — **NEVER the directive body** (AC-I3; body exclusion is by
    /// construction — the packet builder reads only this field). `None` when
    /// no directive is active. Additive — never part of `to_full_context()`.
    pub moment_directive_meta: Option<MomentDirectiveStatus>,
    /// Hygiene trace (DF-79): per-entry rows for carrier-bearing entries —
    /// `{entry_id, applied, skipped, notes}`. `None` when no hygiene pass
    /// ran (no World-KB, activation off, or all entries gated off).
    /// Additive — never part of `to_full_context()` (AC-I6).
    pub hygiene_trace: Option<Vec<crate::hygiene::HygieneTraceEntry>>,
    /// P3 SOUL/Memory projection into the four fixed Character mind headings.
    /// `Some(mind)` emits the headings (SOUL/Memory bodies when present; the
    /// two `ToM` headings always empty); `None` is legacy — empty sections stay
    /// omitted.
    pub character_mind: Option<CharacterMindInput>,
    /// Exact `(entry_id, revision)` pairs for versioned World-KB entries that
    /// were rendered into this moment (post stage-gate). Entries without a
    /// concrete revision are omitted honestly (never synthesized). Never
    /// rendered into [`Self::to_full_context`].
    pub injected_entries: Vec<AssembleExclusionPair>,
}

impl MomentContext {
    /// Assemble the full context string from all sources.
    ///
    /// Follows the spec ordering (§9.2) with domain extensions:
    /// 1. Stage-0 context (system prefix, personality, memories, keywords, experience, prompt)
    /// 2. World state (narrative)
    /// 3. Timeline (narrative)
    /// 4. Moment Directive (V1.150 P0 reserved — only rendered when P1
    ///    fills the slot)
    /// 5. World KB (key blocks — V1.150 P0 slots subdivide this section)
    ///
    /// Empty sections are omitted.
    ///
    /// The Moment Directive section is positioned by `moment_directive_depth`
    /// **within the directive region** (between the Stage-0 block above and
    /// the World Knowledge Base below, spec §1.2 / §3.3): `head` directly
    /// below Stage-0, `mid` between World State and Timeline, `tail` between
    /// Timeline and World KB — P0's reserved position (the default). The
    /// directive can never move below lore or above system.
    #[must_use]
    pub fn to_full_context(&self) -> String {
        let section = |text: Option<&String>, heading: &str| {
            text.filter(|s| !s.is_empty())
                .map(|s| format!("{heading}\n\n{s}\n"))
        };
        let stage0 = (!self.stage0_context.is_empty()).then(|| self.stage0_context.clone());
        let world_state = section(self.world_state.as_ref(), WORLD_STATE_HEADING);
        let timeline = section(self.timeline.as_ref(), TIMELINE_HEADING);
        let directive = section(self.moment_directive.as_ref(), MOMENT_DIRECTIVE_HEADING);
        let world_kb = section(self.world_kb.as_ref(), WORLD_KB_HEADING);
        let character_mind = self
            .character_mind
            .as_ref()
            .map(render_character_mind_headings);

        let mut parts: Vec<Option<String>> = vec![stage0, character_mind];
        match self.moment_directive_depth {
            DirectiveDepth::Head => {
                parts.push(directive);
                parts.push(world_state);
                parts.push(timeline);
                parts.push(world_kb);
            }
            DirectiveDepth::Mid => {
                parts.push(world_state);
                parts.push(directive);
                parts.push(timeline);
                parts.push(world_kb);
            }
            DirectiveDepth::Tail => {
                parts.push(world_state);
                parts.push(timeline);
                parts.push(directive);
                parts.push(world_kb);
            }
        }
        parts.into_iter().flatten().collect::<Vec<_>>().join("\n")
    }

    /// Apply cross-domain token budget truncation.
    ///
    /// Personality section inside Stage-0 is never truncated.
    /// The remaining budget (after personality) is distributed across
    /// `world_state`, `timeline`, and `world_kb` in order.
    ///
    /// When `world_kb` is truncated or empty, `injected_entries` is cleared
    /// conservatively because `MomentContext` does not store per-entry rendered
    /// spans (omitting an entry only causes a safe re-injection next turn,
    /// whereas keeping a dropped entry would silently suppress it).
    /// [`assemble_moment_with_directive`] repopulates the exact surviving pairs
    /// whose complete rendered text remained intact after truncation.
    ///
    /// Token count uses chars/4 heuristic (spec §9.3).
    pub fn apply_cross_domain_truncation(&mut self, max_tokens: usize) {
        let max_chars = max_tokens.saturating_mul(4);

        let (personality_part, rest_stage0) = self.split_stage0_personality();

        let personality_chars = personality_part.chars().count();
        let mut remaining = max_chars.saturating_sub(personality_chars);

        remaining = Self::truncate_section(&mut self.world_state, remaining);
        remaining = Self::truncate_section(&mut self.timeline, remaining);
        let world_kb_before_len = self.world_kb.as_ref().map(String::len);
        remaining = Self::truncate_section(&mut self.world_kb, remaining);
        let world_kb_after_len = self.world_kb.as_ref().map(String::len);
        if world_kb_after_len != world_kb_before_len
            || self.world_kb.as_deref().is_some_and(str::is_empty)
        {
            self.injected_entries.clear();
        }

        if rest_stage0.chars().count() > remaining {
            self.stage0_context = if personality_part.is_empty() {
                Self::truncate_text(&rest_stage0, remaining)
            } else {
                format!(
                    "{personality_part}\n\n{}",
                    Self::truncate_text(&rest_stage0, remaining)
                )
            };
        }
    }

    /// Split `stage0_context` into (`personality_section`, rest).
    ///
    /// Prefers structured delimiter split (`---STAGE0:PERSONALITY:START---` /
    /// `---STAGE0:PERSONALITY:END---`). Falls back to the markdown-header
    /// heuristic for legacy content without delimiters.
    fn split_stage0_personality(&self) -> (String, String) {
        split_stage0_personality(&self.stage0_context)
    }

    /// Truncate a section to fit within `max_chars`, returning remaining chars.
    fn truncate_section(section: &mut Option<String>, max_chars: usize) -> usize {
        section.as_mut().map_or(max_chars, |text| {
            let len = text.chars().count();
            if len > max_chars {
                *text = Self::truncate_text(text, max_chars);
                0
            } else {
                max_chars - len
            }
        })
    }

    /// Truncate text to at most `max_chars` characters, trying to break at line boundaries.
    fn truncate_text(text: &str, max_chars: usize) -> String {
        if text.chars().count() <= max_chars {
            return text.to_string();
        }
        let truncated: String = text.chars().take(max_chars).collect();
        if let Some(pos) = truncated.rfind('\n') {
            truncated[..pos].to_string()
        } else {
            truncated
        }
    }
}

/// Extract the personality section from a Stage-0 context string — the shared
/// helper behind [`MomentContext::split_stage0_personality`] (delimiter
/// protocol first, legacy `## Personality` heuristic fallback). The relation-
/// hop budget reuses it so the personality reservation matches exactly what
/// cross-domain truncation protects (personality is **never** truncated).
fn split_stage0_personality(ctx: &str) -> (String, String) {
    if let (Some(start_pos), Some(end_pos)) = (
        ctx.find(STAGE0_PERSONALITY_START),
        ctx.find(STAGE0_PERSONALITY_END),
    ) {
        let content_start = start_pos + STAGE0_PERSONALITY_START.len();
        if end_pos > content_start {
            let personality_section = ctx[content_start..end_pos].to_string();
            let rest = format!(
                "{}{}",
                &ctx[..start_pos],
                &ctx[end_pos + STAGE0_PERSONALITY_END.len()..]
            );
            return (personality_section, rest);
        }
    }

    ctx.find("## Personality").map_or_else(
        || (String::new(), ctx.to_string()),
        |pos| {
            let after_personality_header = &ctx[pos..];
            let end_of_personality = after_personality_header[14..] // skip "## Personality"
                .find("\n## ")
                .map_or(after_personality_header.len(), |i| 14 + i);

            let personality_section = ctx[pos..pos + end_of_personality].to_string();
            let rest = format!("{}{}", &ctx[..pos], &ctx[pos + end_of_personality..]);
            (personality_section, rest)
        },
    )
}

/// Hop token budget per iteration spec Q1 (architect lock).
///
/// Formula: when `max_tokens` is set, the hop budget is the cross-domain
/// remainder **after** reserving personality (never truncated) +
/// `world_state` + `timeline`, all estimated at chars/4:
///
/// `hop_budget = (max_tokens*4 − personality_chars − world_state_chars −
/// timeline_chars) / 4`, bounded by the caller-provided `hop_max_tokens` cap.
///
/// The engine then further subtracts the primary-matched KB estimate
/// (chars/4 of summary-or-name) before the hop pass, so the effective cap
/// honors "hop remainder after primary KB + `world_state` + `timeline`
/// estimates". When `max_tokens` is absent, only the caller cap applies
/// (`None` ⇒ depth + cycle only).
fn hop_budget_tokens(
    request: &MomentRequest,
    stage0_context: &str,
    world_state: Option<&str>,
    timeline: Option<&str>,
) -> Option<usize> {
    let Some(max_tokens) = request.max_tokens else {
        return request.hop_max_tokens;
    };
    let max_chars = max_tokens.saturating_mul(4);
    let (personality, _) = split_stage0_personality(stage0_context);
    let reserved = personality.chars().count()
        + world_state.map_or(0, |text| text.chars().count())
        + timeline.map_or(0, |text| text.chars().count());
    let remainder = max_chars.saturating_sub(reserved) / 4;
    Some(
        request
            .hop_max_tokens
            .map_or(remainder, |cap| remainder.min(cap)),
    )
}

/// Assemble moment context from all domain sources.
///
/// This is the primary entry point for full moment context assembly.
/// It queries each domain source in sequence and combines the results.
///
/// Uses a [`NoDirectiveStore`] — the Moment Directive slot can never fill on
/// this path (AC-I1b neutral-only byte-equivalence promise). Callers that
/// need the directive inject through
/// [`assemble_moment_with_directive`].
///
/// # Errors
///
/// Individual domain failures are logged but do not fail the entire assembly.
/// If a domain source returns an error, its section is simply omitted from
/// the output. Only the Stage-0 assembly is guaranteed to be present.
///
/// # Type parameters
///
/// - `G`: A [`NarrativeGateway`] implementation for narrative state queries.
/// - `K`: A [`KbStore`] implementation for World-scoped KB queries.
#[allow(clippy::future_not_send)]
pub async fn assemble_moment<G, K>(
    request: &MomentRequest,
    narrative: &G,
    kb_store: &K,
) -> MomentContext
where
    G: NarrativeGateway,
    K: KbStore,
{
    assemble_moment_with_directive(request, narrative, kb_store, &NoDirectiveStore).await
}

/// Assemble moment context with a Moment Directive store (V1.150 P1, DF-75).
///
/// Same flow as [`assemble_moment`], plus the directive step (spec §3):
/// resolve + load the active directive for the work-bound moment, render it
/// into the reserved `moment.directive` slot at its `insert_depth`, and run
/// the post-injection lifecycle (TTL decrement / chapter-advance /
/// scene-clear bookkeeping) after a successful injecting assembly.
///
/// When no directive is active — or the store resolves none — the slot stays
/// empty and the output is byte-identical to [`assemble_moment`] (AC-I1b).
/// The directive section is never truncated (author instruction; like
/// personality, it survives cross-domain truncation).
///
/// # Caller wiring (R-V1150P2-011 accepted — future-wiring note)
///
/// Today only the `platform context assemble-moment` CLI path calls this
/// entry point, threading `creator_id` / `work_id` / `world_id` and the
/// generation stage through [`MomentRequest`]. A future daemon/ACP caller
/// MUST thread the same fields (`creator_id` / `work_id` / `event_id` +
/// `generation_stage`) when it wires MCA assembly — tracked in DF-76 / the
/// daemon-route iteration, not an open defect in shipped code.
///
/// # Type parameters
///
/// - `G`, `K`: as in [`assemble_moment`].
/// - `D`: A [`DirectiveStore`] implementation (composition root adapter over
///   `nexus-local-db`; in-memory stub in tests).
#[allow(clippy::future_not_send)]
#[allow(clippy::too_many_lines)]
pub async fn assemble_moment_with_directive<G, K, D>(
    request: &MomentRequest,
    narrative: &G,
    kb_store: &K,
    directives: &D,
) -> MomentContext
where
    G: NarrativeGateway,
    K: KbStore,
    D: DirectiveStore,
{
    let stage0_context = if request.stage0.max_tokens.is_some() {
        request.stage0.assemble_with_truncation()
    } else {
        request.stage0.assemble()
    };

    let skip_unrestricted_narrative = request
        .actor
        .as_ref()
        .is_some_and(MomentActorContext::is_character);
    let (world_state, timeline) = if skip_unrestricted_narrative {
        (None, None)
    } else if let Some(ref world_id) = request.world_id {
        match fetch_narrative_context(narrative, world_id, request.branch_id.as_deref()).await {
            Ok((ws, tl)) => (ws, tl),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    let activation_scan_text = if request.activation_enabled {
        timeline.as_ref().map_or_else(
            || stage0_context.clone(),
            |tl| format!("{stage0_context}\n{tl}"),
        )
    } else {
        String::new()
    };

    let mut activation_trace: Option<
        Vec<nexus_spoke_adapter::adapter::activation::ActivationTraceEntry>,
    > = None;
    let mut activation_budget: Option<ActivationBudget> = None;
    let mut slot_map: Option<Vec<SlotMapEntry>> = None;
    let mut hygiene_trace: Option<Vec<crate::hygiene::HygieneTraceEntry>> = None;
    let mut rendered_injected: Vec<(AssembleExclusionPair, String)> = Vec::new();
    let world_kb = if let Some(ref world_id) = request.world_id {
        match fetch_world_kb_entries(kb_store, world_id, request).await {
            Ok(entries) if !entries.is_empty() => {
                let surviving =
                    filter_excluded_entries(entries.clone(), request.exclude_injected.as_deref());
                if surviving.is_empty() {
                    None
                } else if request.activation_enabled {
                    let surviving_ids: HashSet<&str> = surviving
                        .iter()
                        .map(|entry| entry.entry_id.as_str())
                        .collect();
                    let excluded_ids: Vec<String> = entries
                        .iter()
                        .filter(|entry| !surviving_ids.contains(entry.entry_id.as_str()))
                        .map(|entry| entry.entry_id.clone())
                        .collect();
                    let activation_result = request.hop_edges.as_deref().map_or_else(
                        || {
                            nexus_spoke_adapter::adapter::activation::apply_activation(
                                &surviving,
                                &activation_scan_text,
                                &[],
                            )
                        },
                        |edges| {
                            let hop_config = HopConfig {
                                max_hops: 2, // architect lock Q1
                                max_hop_tokens: hop_budget_tokens(
                                    request,
                                    &stage0_context,
                                    world_state.as_deref(),
                                    timeline.as_deref(),
                                ),
                            };
                            if excluded_ids.is_empty() {
                                apply_activation_with_hops(
                                    &entries,
                                    &activation_scan_text,
                                    &[],
                                    edges,
                                    &hop_config,
                                )
                            } else {
                                apply_activation_with_hops_and_exclusions(
                                    &entries,
                                    &activation_scan_text,
                                    &[],
                                    edges,
                                    &hop_config,
                                    &excluded_ids,
                                )
                            }
                        },
                    );
                    activation_trace = Some(activation_result.trace);
                    activation_budget = activation_result.budget;
                    let GatedSlotsOutput {
                        rendered,
                        slot_map: map,
                        hygiene_trace: hygiene,
                        rendered_injected: injected,
                    } = render_gated_slots(activation_result.matched, request.generation_stage);
                    slot_map = Some(map);
                    hygiene_trace = Some(hygiene);
                    rendered_injected = injected;
                    rendered
                } else {
                    rendered_injected = collect_rendered_injected_pairs(surviving.iter());
                    Some(slots::format_entries(&surviving))
                }
            }
            _ => None,
        }
    } else {
        None
    };

    let directive = apply_directive(directives, request).await;

    if let Some(d) = &directive {
        slot_map.get_or_insert_with(Vec::new).push(SlotMapEntry {
            entry_id: d.directive_id.clone(),
            slot: "moment.directive".to_string(),
        });
    }

    let mut ctx = MomentContext {
        stage0_context,
        world_state,
        timeline,
        world_kb,
        moment_directive: directive.as_ref().map(|d| d.body.clone()),
        moment_directive_depth: directive
            .as_ref()
            .map_or_else(DirectiveDepth::default, |d| d.insert_depth),
        activation_trace,
        slot_map,
        activation_budget,
        moment_directive_meta: directive.as_ref().map(MomentDirectiveStatus::from),
        hygiene_trace,
        character_mind: request.actor.as_ref().and_then(|a| {
            a.is_character()
                .then(|| a.character_mind.clone().unwrap_or_default())
        }),
        injected_entries: Vec::new(),
    };

    if let Some(max_tokens) = request.max_tokens {
        ctx.apply_cross_domain_truncation(max_tokens);
    }

    ctx.injected_entries =
        retain_intact_injected_entries(rendered_injected, ctx.world_kb.as_deref());

    ctx
}

/// Resolve the active Moment Directive for a request and — when one was
/// injected — run the post-injection lifecycle (spec §3.3: TTL decrement /
/// chapter-advance / scene-clear bookkeeping, best-effort; the store never
/// fails the assembly).
///
/// # Threat model — single-author, local-only (PR #198 P1)
///
/// The load-then-decrement pair is deliberately **non-atomic**: two
/// overlapping same-scope assembles can both load a directive with one use
/// remaining and both render it before either decrements. That is not a
/// realistic local threat — Nexus is single-author, single-active-creator,
/// local-only, with no parallel creators and no background jobs (the same
/// synchronous/proportional discipline V1.80 established for
/// `POST /v1/local/memory/review`). Locking the directive lifecycle would
/// be over-engineering for this threat model, so none is added by design.
#[allow(clippy::future_not_send)]
async fn apply_directive<D: DirectiveStore>(
    directives: &D,
    request: &MomentRequest,
) -> Option<ActiveDirective> {
    let directive = directives
        .load_active(
            request.creator_id.as_deref(),
            request.work_id.as_deref(),
            request.world_id.as_deref(),
        )
        .await;
    if let Some(d) = directive.as_ref() {
        directives
            .after_injection(
                &d.directive_id,
                request.event_id.as_deref(),
                request.work_id.as_deref(),
            )
            .await;
    }
    directive
}

/// V1.150 P2 (DF-75, spec §4 / Q5) — shape the activation-matched World-KB
/// entries into the section body: apply the generation-stage gate
/// ([`slots::apply_stage_gate`]), route the eligible entries into named,
/// ordered slots, and render. `None` (all entries gated off, e.g.
/// `system_maintenance`) yields `None` — the caller omits the whole
/// World-KB section.
///
/// Returns the rendered body plus the post-gate slot map (V1.151 P0, spec
/// §2 H2): which entry landed in which slot **after** the gate ran — the
/// map reflects what actually rendered, not what activation matched — plus
/// the DF-79 hygiene trace (per-entry applied/skipped/notes).
/// Exclude exact `(entry_id, revision)` pairs via `spoke_operations::select_assemble_survivors`.
///
/// Unversioned records (`revision: None`) are never matched by an exclusion
/// pair and are preserved verbatim. Filtering uses a safe `HashSet` keyed by
/// `(entry_id, revision)` so the original `KnowledgeEntryRecord` values stay
/// intact without any `unsafe` code.
fn filter_excluded_entries(
    entries: Vec<KnowledgeEntryRecord>,
    exclude_injected: Option<&[AssembleExclusionPair]>,
) -> Vec<KnowledgeEntryRecord> {
    let Some(pairs) = exclude_injected.filter(|pairs| !pairs.is_empty()) else {
        return entries;
    };
    let wrapped: Vec<KnowledgeEntryForAssemble> = entries
        .iter()
        .map(nexus_spoke_adapter::conversion::knowledge_record_to_spoke)
        .map(KnowledgeEntryForAssemble::from_entry)
        .collect();
    let survivors: HashSet<(&str, Option<u64>)> = select_assemble_survivors(
        &wrapped,
        Some(pairs),
        None,
        AssembleCapabilities {
            exclude_injected: true,
            knowledge_view: false,
        },
    )
    .into_iter()
    .map(|entry| (entry.entry().entry_id.as_str(), entry.entry().revision))
    .collect();
    entries
        .into_iter()
        .filter(|entry| survivors.contains(&(entry.entry_id.as_str(), entry.revision)))
        .collect()
}

/// Collect exact `(entry_id, revision)` pairs alongside each entry's rendered
/// markdown text for entries carrying a concrete revision. Unversioned entries
/// are omitted honestly (never synthesized).
fn collect_rendered_injected_pairs<'a>(
    entries: impl IntoIterator<Item = &'a KnowledgeEntryRecord>,
) -> Vec<(AssembleExclusionPair, String)> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let revision = entry.revision?;
            let entry_id = AssembleExclusionPairEntryId::try_from(entry.entry_id.as_str()).ok()?;
            let rendered = slots::format_entries(std::slice::from_ref(entry));
            Some((AssembleExclusionPair { entry_id, revision }, rendered))
        })
        .collect()
}

/// Filter rendered `(pair, rendered_entry)` candidates to those whose complete
/// rendered text survived inside `world_kb` in emit order, bounded by line
/// starts/ends (so a mid-entry truncation or duplicate line never produces a
/// false positive).
fn retain_intact_injected_entries(
    candidates: Vec<(AssembleExclusionPair, String)>,
    world_kb: Option<&str>,
) -> Vec<AssembleExclusionPair> {
    let Some(world_kb) = world_kb.filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let mut cursor = 0;
    let mut surviving = Vec::with_capacity(candidates.len());
    for (pair, rendered) in candidates {
        if let Some(found) = find_complete_entry_after(world_kb, cursor, &rendered) {
            cursor = found + rendered.len();
            surviving.push(pair);
        }
    }
    surviving
}

/// Find `needle` at or after `from` in `haystack` such that it starts at index
/// 0 or immediately after `\n`, and ends at `haystack.len()` or immediately
/// before `\n`.
fn find_complete_entry_after(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    let mut search_from = from;
    while let Some(rel) = haystack.get(search_from..)?.find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let starts_at_boundary = start == 0
            || haystack
                .as_bytes()
                .get(start.saturating_sub(1))
                .is_some_and(|&b| b == b'\n');
        let ends_at_boundary =
            end == haystack.len() || haystack.as_bytes().get(end).is_some_and(|&b| b == b'\n');
        if starts_at_boundary && ends_at_boundary {
            return Some(start);
        }
        let step = haystack[start..].chars().next()?.len_utf8();
        search_from = start + step;
    }
    None
}

struct GatedSlotsOutput {
    rendered: Option<String>,
    slot_map: Vec<SlotMapEntry>,
    hygiene_trace: Vec<crate::hygiene::HygieneTraceEntry>,
    rendered_injected: Vec<(AssembleExclusionPair, String)>,
}

fn render_gated_slots(
    entries: Vec<KnowledgeEntryRecord>,
    stage: Option<GenerationStage>,
) -> GatedSlotsOutput {
    let gated = slots::apply_stage_gate(entries, stage);
    let (hygiened, hygiene_trace) = crate::hygiene::apply_hygiene(gated);
    let routing = slots::route_slots(hygiened);
    let slot_map = routing.to_slot_map();
    let rendered_injected = collect_rendered_injected_pairs(
        routing
            .before
            .iter()
            .chain(routing.fallback.iter())
            .chain(routing.after.iter())
            .chain(routing.outlets.values().flatten())
            .chain(routing.post_history.iter()),
    );
    GatedSlotsOutput {
        rendered: slots::render_slots(&routing),
        slot_map,
        hygiene_trace,
        rendered_injected,
    }
}

fn render_character_mind_headings(mind: &CharacterMindInput) -> String {
    let soul = mind
        .soul
        .as_deref()
        .filter(|s| !s.is_empty())
        .map_or_default(|s| format!("{s}\n"));
    let memory = if mind.memory.is_empty() {
        String::new()
    } else {
        let lines = mind.memory.join("\n");
        format!("{lines}\n")
    };
    let tom_l1 = if mind.tom_l1.is_empty() {
        String::new()
    } else {
        format!("{}\n", mind.tom_l1.join("\n"))
    };
    let tom_l2_section = if mind.tom_l2.is_empty() {
        format!("{CHARACTER_TOM_L2_HEADING}\n")
    } else {
        format!("{CHARACTER_TOM_L2_HEADING}\n\n{}\n", mind.tom_l2.join("\n"))
    };
    format!(
        "{CHARACTER_SOUL_HEADING}\n\n{soul}{CHARACTER_MEMORY_HEADING}\n\n{memory}{CHARACTER_TOM_L1_HEADING}\n\n{tom_l1}{tom_l2_section}"
    )
}

/// Fetch narrative context (world state + timeline) from the gateway.
// Traits use async fn in trait without Send bounds — same pattern as nexus-narrative.
#[allow(clippy::future_not_send)]
async fn fetch_narrative_context<G: NarrativeGateway>(
    gateway: &G,
    world_id: &str,
    branch_id: Option<&str>,
) -> Result<(Option<String>, Option<String>), nexus_narrative::NarrativeError> {
    let world_state_result = gateway.get_world_state(world_id).await;

    let world_state_text = world_state_result.ok().map(|ws| format_world_state(&ws));

    let timeline_text = match gateway.get_timeline(world_id, branch_id, None).await {
        Ok(events) if !events.is_empty() => Some(format_timeline(&events)),
        _ => None,
    };

    Ok((world_state_text, timeline_text))
}

/// Fetch World KB entries using structured query (no formatting).
///
/// V1.146 P4 T2: extracted so the activation pass can operate on entries
/// before formatting. Callers use `format_entries` (in `slots.rs`) to produce
/// context text.
///
/// # ActorView-only snapshot (HARD, v1.191 P1 T11 — durable §4.2)
///
/// An Actor-bearing assembly returns exactly its admitted snapshot: the rows
/// the caller's `KnowledgeReadScope` already filtered. It never issues a
/// World-wide `KbStore` query, so a missing or incomplete snapshot cannot
/// widen into one; an empty snapshot yields no World-KB section.
///
/// The non-Actor lane (raw World assembly / CLI preview, `actor == None`) is
/// the caller's own admitted store read: `kb_store` must be a scoped store
/// (e.g. `SpokeBackedKbStore`), and MCA holds no authority to widen it.
#[allow(clippy::future_not_send)]
async fn fetch_world_kb_entries<K: KbStore>(
    kb_store: &K,
    world_id: &str,
    request: &MomentRequest,
) -> Result<Vec<KnowledgeEntryRecord>, nexus_knowledge::world_kb::KbStoreError> {
    if let Some(actor) = request.actor.as_ref() {
        return Ok(actor.character_view.admitted_entries().to_vec());
    }
    let mut query = KbQuery::new(world_id);
    if let Some(limit) = request.kb_limit {
        query = query.with_limit(limit);
    }
    if let Some(ref text) = request.kb_text_search {
        query = query.with_text_search(text);
    }
    if let Some(block_type) = request.kb_block_type {
        query = query.with_block_type(block_type);
    }
    let result = kb_store.query(&query).await?;
    Ok(result.items)
}

/// Format a [`WorldState`] into a human-readable context string.
fn format_world_state(ws: &nexus_narrative::WorldState) -> String {
    let mut parts = Vec::new();
    parts.push(format!("**{}** ({})", ws.title, ws.world_id));
    parts.push(format!("Status: {}", ws.status));
    if ws.is_fork {
        parts.push("Fork: yes".to_string());
        if let Some(ref parent) = ws.parent_world_id {
            parts.push(format!("Parent: {parent}"));
        }
    }
    if let Some(ref head) = ws.current_timeline_head_id {
        parts.push(format!("Timeline head: {head}"));
    }
    parts.join("\n")
}

/// Format timeline events into a human-readable context string.
fn format_timeline(events: &[nexus_narrative::timeline_event::TimelineEvent]) -> String {
    let mut lines = Vec::new();
    for event in events {
        let title = event.title.as_deref().unwrap_or("(untitled)");
        let summary = event.summary.as_deref().unwrap_or("");
        let line = if summary.is_empty() {
            format!("- [{}] {} ({})", event.sequence_no, title, event.event_type)
        } else {
            format!(
                "- [{}] {} — {} ({})",
                event.sequence_no, title, summary, event.event_type
            )
        };
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directive::DirectiveTtlKind;
    use nexus_knowledge::world_kb::InMemoryKbStore;
    use nexus_narrative::InMemoryNarrativeGateway;
    use std::sync::Arc;

    /// Helper: create a `Stage0Assembly` with minimal content.
    fn minimal_stage0() -> Stage0Assembly {
        Stage0Assembly {
            personality: "A creative writer.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write chapter 3.".to_string(),
            ..Stage0Assembly::default()
        }
    }

    /// Helper: set up in-memory stores for testing.
    struct TestStores {
        narrative: InMemoryNarrativeGateway<InMemoryKbStore>,
        kb: InMemoryKbStore,
    }

    impl TestStores {
        fn new() -> Self {
            Self {
                narrative: InMemoryNarrativeGateway::new(InMemoryKbStore::new()),
                kb: InMemoryKbStore::new(),
            }
        }
    }

    #[tokio::test]
    async fn moment_assembly_stage0_only_when_no_ids() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0());

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(!ctx.stage0_context.contains("World State"));
        assert!(ctx.world_state.is_none());
        assert!(ctx.timeline.is_none());
        assert!(ctx.world_kb.is_none());
    }

    #[tokio::test]
    async fn moment_assembly_includes_world_state() {
        let stores = TestStores::new();
        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "Test World",
            "test-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);

        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(ctx.world_state.is_some());
        let ws = ctx.world_state.unwrap();
        assert!(ws.contains("Test World"));
        assert!(ws.contains("wld_1"));
    }

    #[tokio::test]
    async fn moment_assembly_includes_timeline() {
        let stores = TestStores::new();
        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "Test World",
            "test-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);

        let event = nexus_narrative::timeline_event::TimelineEvent::new(
            "wld_1",
            "fbk_root",
            nexus_narrative::timeline_event::TimelineEventType::StoryAdvance,
            1,
        );
        stores.narrative.insert_event(event);

        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(ctx.timeline.is_some());
        let tl = ctx.timeline.unwrap();
        assert!(tl.contains("story_advance"));
    }

    #[tokio::test]
    async fn moment_assembly_world_not_found_gives_none() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0()).with_world("wld_ghost");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(ctx.world_state.is_none());
        assert!(ctx.timeline.is_none());
    }

    #[tokio::test]
    async fn full_context_assembles_all_sections() {
        let stores = TestStores::new();

        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "Full World",
            "full-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);

        let mut event = nexus_narrative::timeline_event::TimelineEvent::new(
            "wld_1",
            "fbk_root",
            nexus_narrative::timeline_event::TimelineEventType::StoryAdvance,
            1,
        );
        event.title = Some("The Beginning".to_string());
        stores.narrative.insert_event(event);

        let kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
        );
        stores.kb.insert_knowledge_entry(kb).await.unwrap();

        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        let full = ctx.to_full_context();
        assert!(
            full.contains(WORLD_STATE_HEADING),
            "should have world state"
        );
        assert!(full.contains(TIMELINE_HEADING), "should have timeline");
        assert!(full.contains(WORLD_KB_HEADING), "should have world KB");
        assert!(full.contains("Full World"));
        assert!(full.contains("The Beginning"));
        assert!(full.contains("Hero"));
    }

    #[tokio::test]
    async fn full_context_omits_empty_sections() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0());

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let full = ctx.to_full_context();

        assert!(!full.contains(WORLD_STATE_HEADING));
        assert!(!full.contains(TIMELINE_HEADING));
        assert!(!full.contains(WORLD_KB_HEADING));
        assert!(!full.contains(CHARACTER_SOUL_HEADING));
        assert!(!full.contains(CHARACTER_MEMORY_HEADING));
        assert!(!full.contains(CHARACTER_TOM_L1_HEADING));
        assert!(!full.contains(CHARACTER_TOM_L2_HEADING));
    }

    #[tokio::test]
    async fn character_mode_renders_empty_mind_headings_without_world_fallback() {
        let stores = TestStores::new();
        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "SecretNarrativeWorld",
            "secret-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);
        let mut event = nexus_narrative::timeline_event::TimelineEvent::new(
            "wld_1",
            "fbk_root",
            nexus_narrative::timeline_event::TimelineEventType::StoryAdvance,
            1,
        );
        event.title = Some("SecretTimelineBeat".to_string());
        stores.narrative.insert_event(event);
        let secret = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "SecretWorldRow",
        );
        stores.kb.insert_knowledge_entry(secret).await.unwrap();
        let allowed = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "AdmittedAda",
        );
        let request = MomentRequest::new(Stage0Assembly {
            user_prompt: "Act.".to_string(),
            personality: "Creator SOUL must not leak.".to_string(),
            ..Stage0Assembly::default()
        })
        .with_world("wld_1")
        .with_actor(MomentActorContext::character(
            CharacterViewInput::from_entries(vec![allowed]),
        ));

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let full = ctx.to_full_context();
        assert!(full.contains(CHARACTER_SOUL_HEADING));
        assert!(full.contains(CHARACTER_MEMORY_HEADING));
        assert!(full.contains(CHARACTER_TOM_L1_HEADING));
        assert!(full.contains(CHARACTER_TOM_L2_HEADING));
        assert!(full.contains("AdmittedAda"));
        assert!(!full.contains("SecretWorldRow"));
        assert!(!full.contains("SecretNarrativeWorld"));
        assert!(!full.contains("SecretTimelineBeat"));
        assert!(!full.contains(WORLD_STATE_HEADING));
        assert!(!full.contains(TIMELINE_HEADING));
        let soul = full.find(CHARACTER_SOUL_HEADING).unwrap();
        let mem = full.find(CHARACTER_MEMORY_HEADING).unwrap();
        let l1 = full.find(CHARACTER_TOM_L1_HEADING).unwrap();
        let l2 = full.find(CHARACTER_TOM_L2_HEADING).unwrap();
        assert!(soul < mem && mem < l1 && l1 < l2);
    }

    #[tokio::test]
    async fn creator_actor_mode_renders_admitted_union_not_unrestricted_kb() {
        let stores = TestStores::new();
        let secret = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Item,
            "SecretWorldRow",
        );
        stores.kb.insert_knowledge_entry(secret).await.unwrap();
        let admitted = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Item,
            "AdmittedUnionRow",
        );
        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_actor(MomentActorContext::creator_with_view(
                CharacterViewInput::from_entries(vec![admitted]),
            ));
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let full = ctx.to_full_context();
        assert!(full.contains("AdmittedUnionRow"));
        assert!(!full.contains("SecretWorldRow"));
        assert!(!full.contains(CHARACTER_SOUL_HEADING));
    }

    #[tokio::test]
    async fn actor_token_budget_truncates_oversized_admitted_content() {
        let stores = TestStores::new();
        let mut huge = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Item,
            "HugeAdmitted",
        );
        huge.body = Some(
            nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryBody {
                summary: Some("X".repeat(8000)),
                ..Default::default()
            },
        );
        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_max_tokens(20)
            .with_actor(MomentActorContext::character(
                CharacterViewInput::from_entries(vec![huge]),
            ));
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let full = ctx.to_full_context();
        assert!(full.chars().count() < 8000);
        assert!(full.contains(CHARACTER_SOUL_HEADING));
    }

    #[test]
    fn stage0_legacy_empty_section_omission_unchanged() {
        let output = Stage0Assembly {
            personality: String::new(),
            experience: String::new(),
            user_prompt: "Task.".to_string(),
            ..Stage0Assembly::default()
        }
        .assemble();
        assert!(!output.contains("## Personality"));
        assert!(!output.contains(CHARACTER_SOUL_HEADING));
        assert!(output.contains("Task."));
    }

    #[tokio::test]
    async fn assemble_moment_reserves_directive_slot_empty() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        assert!(
            ctx.moment_directive.is_none(),
            "P0 must leave the reserved directive slot empty"
        );
        let full = ctx.to_full_context();
        assert!(
            !full.contains(MOMENT_DIRECTIVE_HEADING),
            "P0 must not render the Moment Directive section"
        );
    }

    #[test]
    fn to_full_context_renders_directive_between_timeline_and_world_kb() {
        let ctx = MomentContext {
            stage0_context: "stage0".to_string(),
            world_state: Some("ws".to_string()),
            timeline: Some("tl".to_string()),
            moment_directive: Some("Keep the prose terse.".to_string()),
            world_kb: Some("kb".to_string()),
            ..MomentContext::default()
        };
        let full = ctx.to_full_context();
        let timeline_pos = full.find(TIMELINE_HEADING).expect("timeline heading");
        let directive_pos = full
            .find(MOMENT_DIRECTIVE_HEADING)
            .expect("directive heading");
        let world_kb_pos = full.find(WORLD_KB_HEADING).expect("world KB heading");
        assert!(
            timeline_pos < directive_pos && directive_pos < world_kb_pos,
            "directive must sit between Timeline and World Knowledge Base"
        );
        assert!(
            full.contains("Keep the prose terse."),
            "directive body present"
        );
    }

    #[test]
    fn to_full_context_omits_empty_directive() {
        let ctx = MomentContext {
            stage0_context: "stage0".to_string(),
            moment_directive: Some(String::new()),
            ..MomentContext::default()
        };
        assert!(!ctx.to_full_context().contains(MOMENT_DIRECTIVE_HEADING));
    }

    #[derive(Default)]
    struct TestDirectiveStore {
        active: Option<ActiveDirective>,
        #[allow(clippy::type_complexity)]
        calls: Arc<std::sync::Mutex<Vec<(String, Option<String>, Option<String>)>>>,
    }

    impl TestDirectiveStore {
        fn with_directive(active: ActiveDirective) -> Self {
            Self {
                active: Some(active),
                ..Self::default()
            }
        }

        fn after_injection_calls(&self) -> Vec<(String, Option<String>, Option<String>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[allow(clippy::unused_async_trait_impl)]
    impl DirectiveStore for TestDirectiveStore {
        async fn load_active(
            &self,
            _creator_id: Option<&str>,
            _work_id: Option<&str>,
            _world_id: Option<&str>,
        ) -> Option<ActiveDirective> {
            self.active.clone()
        }

        async fn after_injection(
            &self,
            directive_id: &str,
            event_id: Option<&str>,
            work_id: Option<&str>,
        ) {
            self.calls.lock().unwrap().push((
                directive_id.to_string(),
                event_id.map(ToOwned::to_owned),
                work_id.map(ToOwned::to_owned),
            ));
        }
    }

    /// Helper: a directive with the given depth and a distinctive body.
    fn active_directive(depth: DirectiveDepth) -> ActiveDirective {
        ActiveDirective {
            directive_id: "dir_1".to_string(),
            body: "Keep the prose terse.".to_string(),
            insert_depth: depth,
            ttl_kind: DirectiveTtlKind::Generations,
            clear_on_scene_change: false,
            ttl_remaining: Some(3),
            status: "active".to_string(),
            scope_kind: "work".to_string(),
            scope_id: "wrk_1".to_string(),
        }
    }

    /// Seed a world + a timeline event so `world_state` and `timeline` are
    /// both present (the directive region has three interior positions).
    // Kept async for symmetric call shape with the other seed helpers; the
    // body is synchronous.
    #[allow(clippy::unused_async)]
    async fn seed_world_and_timeline(stores: &TestStores) {
        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "Test World",
            "test-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);
        let event = nexus_narrative::timeline_event::TimelineEvent::new(
            "wld_1",
            "fbk_root",
            nexus_narrative::timeline_event::TimelineEventType::StoryAdvance,
            1,
        );
        stores.narrative.insert_event(event);
    }

    #[tokio::test]
    async fn directive_injects_into_reserved_slot_with_lifecycle() {
        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;
        let kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
        );
        stores.kb.insert_knowledge_entry(kb).await.unwrap();
        let store = TestDirectiveStore::with_directive(active_directive(DirectiveDepth::Tail));

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_creator("ctr_1")
            .with_work("wrk_1")
            .with_event("evt_1");
        let ctx =
            assemble_moment_with_directive(&request, &stores.narrative, &stores.kb, &store).await;

        assert_eq!(
            ctx.moment_directive.as_deref(),
            Some("Keep the prose terse."),
            "the active directive body fills the reserved slot"
        );
        assert_eq!(ctx.moment_directive_depth, DirectiveDepth::Tail);

        let full = ctx.to_full_context();
        let timeline_pos = full.find(TIMELINE_HEADING).expect("timeline heading");
        let directive_pos = full
            .find(MOMENT_DIRECTIVE_HEADING)
            .expect("directive heading");
        let world_kb_pos = full.find(WORLD_KB_HEADING).expect("world KB heading");
        assert!(
            timeline_pos < directive_pos && directive_pos < world_kb_pos,
            "tail directive sits between Timeline and World Knowledge Base"
        );
        assert!(
            ctx.stage0_context.contains("A creative writer."),
            "personality is never replaced or truncated"
        );

        assert_eq!(
            store.after_injection_calls(),
            vec![(
                "dir_1".to_string(),
                Some("evt_1".to_string()),
                Some("wrk_1".to_string())
            )],
            "after_injection must run once per injecting assemble"
        );
    }

    #[tokio::test]
    async fn directive_depth_positions_section_within_region() {
        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;
        let kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
        );
        stores.kb.insert_knowledge_entry(kb).await.unwrap();

        for (depth, expected) in [
            (DirectiveDepth::Head, ("stage0", "directive", "world state")),
            (
                DirectiveDepth::Mid,
                ("world state", "directive", "timeline"),
            ),
            (DirectiveDepth::Tail, ("timeline", "directive", "world KB")),
        ] {
            let store = TestDirectiveStore::with_directive(active_directive(depth));
            let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");
            let ctx =
                assemble_moment_with_directive(&request, &stores.narrative, &stores.kb, &store)
                    .await;
            let full = ctx.to_full_context();

            let marker = |label: &str| -> usize {
                match label {
                    "stage0" => full.find("Write chapter 3.").expect("stage0 prompt"),
                    "world state" => full.find(WORLD_STATE_HEADING).expect("world state heading"),
                    "timeline" => full.find(TIMELINE_HEADING).expect("timeline heading"),
                    "directive" => full
                        .find(MOMENT_DIRECTIVE_HEADING)
                        .expect("directive heading"),
                    "world KB" => full.find(WORLD_KB_HEADING).expect("world KB heading"),
                    other => panic!("unknown marker {other:?}"),
                }
            };
            let (a, b, c) = expected;
            assert!(
                marker(a) < marker(b) && marker(b) < marker(c),
                "depth {depth:?}: expected order {a} < {b} < {c}, got:\n{full}"
            );
        }
    }

    #[tokio::test]
    async fn no_active_directive_is_byte_equivalent_to_plain_assembly() {
        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;
        let store = TestDirectiveStore::default();

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_creator("ctr_1")
            .with_work("wrk_1")
            .with_event("evt_1");
        let plain = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let with_store =
            assemble_moment_with_directive(&request, &stores.narrative, &stores.kb, &store).await;

        assert_eq!(
            plain.to_full_context(),
            with_store.to_full_context(),
            "empty directive store must be byte-equivalent to the no-store path"
        );
        assert!(with_store.moment_directive.is_none());
        assert!(
            store.after_injection_calls().is_empty(),
            "no directive injected ⇒ no lifecycle call"
        );
    }

    #[tokio::test]
    async fn directive_never_leaks_into_activation_trace_or_world_kb() {
        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Character,
                "Hero",
                "kb_hero",
                Some(serde_json::json!({"activation": {"keys": ["king"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();

        let stage0 = Stage0Assembly {
            personality: "A king rules the land.".to_string(),
            ..minimal_stage0()
        };
        let store = TestDirectiveStore::with_directive(active_directive(DirectiveDepth::Head));
        let request = MomentRequest::new(stage0)
            .with_world("wld_1")
            .with_creator("ctr_1");
        let ctx =
            assemble_moment_with_directive(&request, &stores.narrative, &stores.kb, &store).await;

        assert_eq!(
            ctx.moment_directive.as_deref(),
            Some("Keep the prose terse.")
        );
        let trace = ctx.activation_trace.expect("activation trace present");
        assert!(
            trace.iter().any(|t| t.entry_id == "kb_hero" && t.accepted),
            "activation trace still carries KB entries"
        );
        let trace_json = serde_json::to_string(&trace).expect("trace serializes");
        assert!(
            !trace_json.contains("Keep the prose terse."),
            "directive body must never appear in activation_trace (AC-I3)"
        );
        let kb_text = ctx.world_kb.expect("world KB present");
        assert!(
            !kb_text.contains("Keep the prose terse."),
            "directive body must never appear in the World-KB section (AC-I3)"
        );
        assert!(
            kb_text.contains("Hero"),
            "activated KB entry still renders normally"
        );
    }

    #[tokio::test]
    async fn moment_context_preserves_stage0_content() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0());

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(ctx.stage0_context.contains("A creative writer."));
        assert!(ctx.stage0_context.contains("Write chapter 3."));
    }

    /// C2.2: KB query respects `kb_limit` — seeded multi-block, limit 1 yields single line.
    #[tokio::test]
    async fn kb_query_respects_limit() {
        let stores = TestStores::new();

        let kb1 = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
        );
        let kb2 = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Scene,
            "Castle",
        );
        stores.kb.insert_knowledge_entry(kb1).await.unwrap();
        stores.kb.insert_knowledge_entry(kb2).await.unwrap();

        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        assert!(kb_text.contains("Hero"), "unlimited KB should contain Hero");
        assert!(
            kb_text.contains("Castle"),
            "unlimited KB should contain Castle"
        );

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_kb_limit(1);
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        let has_hero = kb_text.contains("Hero");
        let has_castle = kb_text.contains("Castle");
        assert!(
            has_hero ^ has_castle,
            "kb_limit=1 should return exactly one block, got: {kb_text}"
        );
    }

    /// C2.2: KB query respects `kb_text_search` filter.
    #[tokio::test]
    async fn kb_query_respects_text_search() {
        let stores = TestStores::new();

        let kb1 = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
        );
        let kb2 = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Scene,
            "Castle",
        );
        stores.kb.insert_knowledge_entry(kb1).await.unwrap();
        stores.kb.insert_knowledge_entry(kb2).await.unwrap();

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_kb_text_search("her");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        assert!(
            kb_text.contains("Hero"),
            "text_search='her' should match Hero"
        );
        assert!(
            !kb_text.contains("Castle"),
            "text_search='her' should not match Castle"
        );
    }

    /// C2.3: Cross-domain truncation bounds total output.
    #[tokio::test]
    async fn cross_domain_truncation_respects_budget() {
        let stores = TestStores::new();

        let world = nexus_narrative::world::World::new(
            "wld_1",
            "ctr_test",
            "A very long world title that should be truncated",
            "test-world",
            nexus_contracts::Visibility::Private,
            nexus_contracts::TimePolicy::Manual,
        );
        stores.narrative.insert_world(world);

        let kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero with a long description",
        );
        stores.kb.insert_knowledge_entry(kb).await.unwrap();

        let request_no_budget = MomentRequest::new(minimal_stage0()).with_world("wld_1");
        let ctx_full = assemble_moment(&request_no_budget, &stores.narrative, &stores.kb).await;
        let full_len = ctx_full.to_full_context().chars().count();

        let request_budget = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_max_tokens(50); // 200 chars budget
        let ctx_budget = assemble_moment(&request_budget, &stores.narrative, &stores.kb).await;
        let budget_len = ctx_budget.to_full_context().chars().count();

        assert!(
            budget_len <= full_len,
            "truncated output ({budget_len}) should not exceed full output ({full_len})"
        );

        assert!(
            ctx_budget.stage0_context.contains("A creative writer."),
            "personality must survive truncation"
        );
    }

    #[test]
    fn split_personality_uses_delimiter_path() {
        let asm = Stage0Assembly {
            personality: "Bold and creative writer.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write chapter 3.".to_string(),
            ..Stage0Assembly::default()
        };
        let stage0_text = asm.assemble();

        let ctx = MomentContext {
            stage0_context: stage0_text,
            world_state: Some("World state data.".to_string()),
            timeline: None,
            world_kb: None,
            moment_directive: None,
            moment_directive_depth: DirectiveDepth::default(),
            activation_trace: None,
            slot_map: None,
            activation_budget: None,
            moment_directive_meta: None,
            hygiene_trace: None,
            character_mind: None,
            injected_entries: Vec::new(),
        };

        let (personality, rest) = ctx.split_stage0_personality();
        assert!(
            personality.contains("Bold and creative writer."),
            "personality section must contain the personality body"
        );
        assert!(
            personality.contains("## Personality"),
            "personality section must contain the heading"
        );
        assert!(
            !rest.contains("Bold and creative writer."),
            "rest must not contain personality body"
        );
        assert!(rest.contains("10 years."), "rest must contain experience");
    }

    #[test]
    fn split_personality_delimiter_round_trip() {
        let asm = Stage0Assembly {
            system_prefix: "System prefix.".to_string(),
            personality: "Creative soul.".to_string(),
            experience: "5 years.".to_string(),
            user_prompt: "Do task.".to_string(),
            ..Stage0Assembly::default()
        };
        let stage0_text = asm.assemble();

        let mut ctx = MomentContext {
            stage0_context: stage0_text,
            world_state: Some("Some world state.".to_string()),
            timeline: Some("Timeline events.".to_string()),
            world_kb: None,
            moment_directive: None,
            moment_directive_depth: DirectiveDepth::default(),
            activation_trace: None,
            slot_map: None,
            activation_budget: None,
            moment_directive_meta: None,
            hygiene_trace: None,
            character_mind: None,
            injected_entries: Vec::new(),
        };

        ctx.apply_cross_domain_truncation(50);

        assert!(
            ctx.stage0_context.contains("Creative soul."),
            "personality must survive truncation round-trip"
        );
    }

    #[test]
    fn split_personality_r13_scenario_no_false_split() {
        let asm = Stage0Assembly {
            personality: "A writer with goals.\n\n## Goals\n- Write daily\n- Be bold".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Continue.".to_string(),
            ..Stage0Assembly::default()
        };
        let stage0_text = asm.assemble();

        let ctx = MomentContext {
            stage0_context: stage0_text,
            ..MomentContext::default()
        };

        let (personality, _rest) = ctx.split_stage0_personality();
        assert!(
            personality.contains("Write daily"),
            "personality with embedded ## sub-headers must not be prematurely truncated"
        );
        assert!(
            personality.contains("Be bold"),
            "full personality content must be captured"
        );
    }

    #[test]
    fn split_personality_legacy_heuristic_fallback() {
        let legacy_content =
            "System prefix.\n\n## Personality\n\nA creative soul.\n\n## Experience\n\n10 years.\n";

        let ctx = MomentContext {
            stage0_context: legacy_content.to_string(),
            ..MomentContext::default()
        };

        let (personality, rest) = ctx.split_stage0_personality();
        assert!(
            personality.contains("A creative soul."),
            "legacy heuristic must extract personality"
        );
        assert!(
            !personality.contains("10 years"),
            "legacy heuristic must not include experience"
        );
        assert!(rest.contains("10 years"), "rest must contain experience");
    }

    fn kb_entry_with_modules(
        world_id: &str,
        block_type: nexus_contracts::BlockType,
        name: &str,
        entry_id: &str,
        modules: Option<serde_json::Value>,
    ) -> KnowledgeEntryRecord {
        let mut entry = KnowledgeEntryRecord::new(world_id, block_type, name);
        entry.entry_id = entry_id.to_string();
        entry.modules = modules;
        entry
    }

    #[tokio::test]
    async fn activation_flag_off_includes_all_entries() {
        let stores = TestStores::new();

        let hero = kb_entry_with_modules(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "Hero",
            "kb_h",
            Some(serde_json::json!({"activation": {"keys": ["hero"], "logic": "and_any"}})),
        );
        stores.kb.insert_knowledge_entry(hero).await.unwrap();

        let castle = kb_entry_with_modules(
            "wld_1",
            nexus_contracts::BlockType::Scene,
            "Castle",
            "kb_c",
            None,
        );
        stores.kb.insert_knowledge_entry(castle).await.unwrap();

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_activation_enabled(false);
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        assert!(kb_text.contains("Hero"), "flag OFF: all entries appear");
        assert!(kb_text.contains("Castle"), "flag OFF: all entries appear");
    }

    #[tokio::test]
    async fn activation_off_hinted_entries_emit_flat_v149_block() {
        // Off-switch (V1.149 escape hatch, lock #1 — "off ⇒ every candidate
        // entry unchanged", V1.146 flag-off semantics): slot routing is an
        // activation-product shaping step and MUST NOT run when activation is
        // disabled. Entries carrying `position_hint` / `outlet` hints render
        // as the V1.149 flat block — byte-identical, with no `### World
        // (Before)` / `### Outlet:` / `### Style (Post-History)` sub-headings.
        let stores = TestStores::new();
        for (name, id, modules) in [
            (
                "Rules",
                "kb_rules",
                Some(serde_json::json!({"activation": {"position_hint": "before_defs"}})),
            ),
            (
                "Style Note",
                "kb_style",
                Some(
                    serde_json::json!({"activation": {"position_hint": "outlet", "outlet": "style.post_history"}}),
                ),
            ),
            (
                "Open Lore",
                "kb_open",
                Some(
                    serde_json::json!({"activation": {"position_hint": "outlet", "outlet": "zone.z"}}),
                ),
            ),
            ("Neutral", "kb_neutral", None),
        ] {
            stores
                .kb
                .insert_knowledge_entry(kb_entry_with_modules(
                    "wld_1",
                    nexus_contracts::BlockType::Character,
                    name,
                    id,
                    modules,
                ))
                .await
                .unwrap();
        }

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_activation_enabled(false);
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.expect("world_kb must be present");

        for name in ["Rules", "Style Note", "Open Lore", "Neutral"] {
            assert!(kb_text.contains(name), "off-switch: {name} must appear");
        }
        assert!(
            !kb_text.contains("### "),
            "off-switch must not render slot sub-headings, got: {kb_text}"
        );

        let items = stores
            .kb
            .query(&nexus_knowledge::world_kb::KbQuery::new("wld_1"))
            .await
            .expect("query succeeds")
            .items;
        let expected = slots::format_entries(&items);
        assert_eq!(
            kb_text, expected,
            "off-switch output must be byte-identical to the V1.149 flat block"
        );
    }

    #[tokio::test]
    async fn activation_flag_on_no_activation_module_includes_all() {
        let stores = TestStores::new();

        for (id, name, bt) in [
            ("kb_a", "Hero", nexus_contracts::BlockType::Character),
            ("kb_b", "Castle", nexus_contracts::BlockType::Scene),
            ("kb_c", "Forest", nexus_contracts::BlockType::Scene),
        ] {
            let entry = kb_entry_with_modules("wld_1", bt, name, id, None);
            stores.kb.insert_knowledge_entry(entry).await.unwrap();
        }

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_activation_enabled(true);

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        assert!(kb_text.contains("Hero"));
        assert!(kb_text.contains("Castle"));
        assert!(kb_text.contains("Forest"));
    }

    #[tokio::test]
    async fn activation_default_on_filters_unmatched_entries() {
        let stores = TestStores::new();

        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Character,
                "Hero",
                "kb_hero",
                Some(serde_json::json!({"activation": {"keys": ["king"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Scene,
                "Castle",
                "kb_castle",
                Some(serde_json::json!({"activation": {"keys": ["dragon"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Scene,
                "Forest",
                "kb_forest",
                None,
            ))
            .await
            .unwrap();

        let stage0 = Stage0Assembly {
            personality: "A king rules the land.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write chapter 3.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.unwrap();
        assert!(
            kb_text.contains("Hero"),
            "Hero should match 'king' in stage0"
        );
        assert!(
            !kb_text.contains("Castle"),
            "Castle should be filtered (no 'dragon' match)"
        );
        assert!(
            kb_text.contains("Forest"),
            "Forest (neutral, no modules) should survive activation"
        );
    }

    #[tokio::test]
    async fn hygiene_transform_applies_at_emission_and_stored_body_unchanged() {
        let stores = TestStores::new();
        let mut kb =
            KnowledgeEntryRecord::new("wld_1", nexus_contracts::BlockType::Character, "Hero");
        kb.entry_id = "kb_hygiene".to_string();
        kb.body = Some(
            nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryBody {
                summary: Some("The hero fights the dragon".to_string()),
                attributes: Some(serde_json::json!({
                    "hygiene": [{ "pattern": "dragon", "replacement": "wyrm" }]
                })),
                ..Default::default()
            },
        );
        kb.modules =
            Some(serde_json::json!({"activation": {"keys": ["hero"], "logic": "and_any"}}));
        stores.kb.insert_knowledge_entry(kb).await.unwrap();

        let stage0 = Stage0Assembly {
            personality: "A hero rises.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write chapter 3.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.expect("world_kb must render");
        assert!(
            kb_text.contains("wyrm"),
            "emitted summary must carry the transform"
        );
        assert!(
            !kb_text.contains("dragon"),
            "emitted summary must not carry the raw text"
        );

        let trace = ctx.hygiene_trace.expect("hygiene trace must be captured");
        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].entry_id, "kb_hygiene");
        assert_eq!(trace[0].applied, 1);
        assert_eq!(trace[0].skipped, 0);

        let stored_entry = stores.kb.get_knowledge_entry("kb_hygiene").await.unwrap();
        let stored_summary = stored_entry
            .body
            .expect("stored body")
            .summary
            .expect("stored summary");
        assert_eq!(stored_summary, "The hero fights the dragon");
    }

    #[tokio::test]
    async fn hygiene_neutral_entries_byte_identical_and_no_trace_rows() {
        let stores = TestStores::new();
        for (id, name) in [("kb_a", "Hero"), ("kb_b", "Castle")] {
            let mut kb =
                KnowledgeEntryRecord::new("wld_1", nexus_contracts::BlockType::Character, name);
            kb.entry_id = id.to_string();
            kb.body = Some(
                nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryBody {
                    summary: Some(format!("{name} summary")),
                    ..Default::default()
                },
            );
            stores.kb.insert_knowledge_entry(kb).await.unwrap();
        }

        let request = MomentRequest::new(minimal_stage0()).with_world("wld_1");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.expect("world_kb must render");
        assert!(kb_text.contains("Hero summary"));
        assert!(kb_text.contains("Castle summary"));
        let trace = ctx
            .hygiene_trace
            .expect("hygiene pass ran on the activation-on path");
        assert_eq!(trace, Vec::<crate::hygiene::HygieneTraceEntry>::new());
    }

    #[tokio::test]
    async fn hygiene_carrier_survives_edit_patch_round_trip() {
        let stores = TestStores::new();
        let mut kb =
            KnowledgeEntryRecord::new("wld_1", nexus_contracts::BlockType::Character, "Hero");
        kb.entry_id = "kb_hygiene".to_string();
        kb.body = Some(
            nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryBody {
                summary: Some("The hero fights the dragon".to_string()),
                ..Default::default()
            },
        );
        kb.modules =
            Some(serde_json::json!({"activation": {"keys": ["hero"], "logic": "and_any"}}));
        stores.kb.insert_knowledge_entry(kb).await.unwrap();

        let patched: nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryBody =
            serde_json::from_str(
                r#"{"summary":"The hero fights the dragon","attributes":{"hygiene":[{"pattern":"dragon","replacement":"wyrm"}]}}"#,
            )
            .expect("patch body must parse");
        let mut stored_entry = stores.kb.get_knowledge_entry("kb_hygiene").await.unwrap();
        stored_entry.body = Some(patched);
        stores
            .kb
            .update_knowledge_entry(stored_entry)
            .await
            .unwrap();

        let re_read = stores.kb.get_knowledge_entry("kb_hygiene").await.unwrap();
        let attrs = re_read
            .body
            .expect("stored body")
            .attributes
            .expect("stored attributes");
        assert_eq!(attrs["hygiene"][0]["pattern"], "dragon");

        let stage0 = Stage0Assembly {
            personality: "A hero rises.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write chapter 3.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.expect("world_kb must render");
        assert!(
            kb_text.contains("wyrm"),
            "patched carrier must drive the transform"
        );
    }

    #[tokio::test]
    async fn activation_default_on_and_all_requires_all_keys_with_secondary() {
        let stores = TestStores::new();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Character,
                "Royal Guard",
                "kb_guard",
                Some(
                    serde_json::json!({"activation": {"keys": ["king", "throne"], "secondary_keys": ["guard"], "logic": "and_all"}}),
                ),
            ))
            .await
            .unwrap();

        let stage0 = Stage0Assembly {
            personality: "The king sat on the throne while the guard stood watch.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        assert!(ctx.world_kb.is_some(), "all 3 keys matched → entry present");
        assert!(ctx.world_kb.unwrap().contains("Royal Guard"));
    }

    #[tokio::test]
    async fn activation_default_on_not_any_excludes_when_secondary_matches() {
        let stores = TestStores::new();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Character,
                "Orc Warlord",
                "kb_orc",
                Some(
                    serde_json::json!({"activation": {"keys": ["orc"], "secondary_keys": ["army"], "logic": "not_any"}}),
                ),
            ))
            .await
            .unwrap();

        let stage0 = Stage0Assembly {
            personality: "The orc army marched forward.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        assert!(
            ctx.world_kb.is_none(),
            "Orc Warlord excluded by not_any (secondary 'army' matched) → no entries remain"
        );
    }

    #[tokio::test]
    async fn activation_empty_world_yields_none() {
        let stores = TestStores::new();
        let request = MomentRequest::new(minimal_stage0()).with_world("wld_ghost");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        assert!(ctx.world_kb.is_none());
    }

    #[tokio::test]
    async fn activation_timeline_participates_in_scan() {
        use nexus_narrative::timeline_event::{TimelineEvent, TimelineEventType};
        let stores = TestStores::new();

        let mut event = TimelineEvent::new("wld_1", "fbk_root", TimelineEventType::StoryAdvance, 1);
        event.title = Some("The dawn dock heist".to_string());
        stores.narrative.insert_event(event);

        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Scene,
                "Dawn Dock",
                "kb_dock",
                Some(serde_json::json!({"activation": {"keys": ["heist"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Character,
                "Ghost",
                "kb_ghost",
                Some(serde_json::json!({"activation": {"keys": ["necromancer"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();

        let stage0 = Stage0Assembly {
            personality: "A quiet village morning.".to_string(),
            experience: "10 years.".to_string(),
            user_prompt: "Write the next beat.".to_string(),
            ..Stage0Assembly::default()
        };
        let request = MomentRequest::new(stage0).with_world("wld_1");

        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.expect("world_kb must be present");
        assert!(
            kb_text.contains("Dawn Dock"),
            "timeline title 'dawn dock' must activate the entry under default-on"
        );
        assert!(
            !kb_text.contains("Ghost"),
            "Ghost must be filtered (key appears nowhere)"
        );
    }

    fn hop_edge(from_id: &str, to_id: &str, relation_type: &str) -> HopEdge {
        HopEdge {
            relation_id: format!("rel_{from_id}_{to_id}"),
            from_id: from_id.to_string(),
            to_id: to_id.to_string(),
            relation_type: relation_type.to_string(),
        }
    }

    fn stage0_with(personality: &str) -> Stage0Assembly {
        Stage0Assembly {
            personality: personality.to_string(),
            ..minimal_stage0()
        }
    }

    /// Seed: Harbor (fires on "king"), Dawn Dock (key "dragon" — no match),
    /// Harbor Guild (key "elf" — no match). Edges: Harbor→Dawn Dock→Guild.
    async fn seed_hop_fixture(stores: &TestStores) {
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Scene,
                "Harbor",
                "kb_harbor",
                Some(serde_json::json!({"activation": {"keys": ["king"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Scene,
                "Dawn Dock",
                "kb_dock",
                Some(serde_json::json!({"activation": {"keys": ["dragon"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(kb_entry_with_modules(
                "wld_1",
                nexus_contracts::BlockType::Organization,
                "Harbor Guild",
                "kb_guild",
                Some(serde_json::json!({"activation": {"keys": ["elf"], "logic": "and_any"}})),
            ))
            .await
            .unwrap();
    }

    fn hop_fixture_edges() -> Vec<HopEdge> {
        vec![
            hop_edge("kb_harbor", "kb_dock", "located_in"),
            hop_edge("kb_dock", "kb_guild", "member_of"),
        ]
    }

    #[tokio::test]
    async fn activation_hops_pull_graph_neighbors() {
        let stores = TestStores::new();
        seed_hop_fixture(&stores).await;

        let request = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(hop_fixture_edges());
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.expect("world_kb must be present");
        assert!(kb_text.contains("Harbor"), "primary hit present");
        assert!(
            kb_text.contains("Dawn Dock"),
            "1-hop neighbor pulled without keyword match"
        );
        assert!(
            kb_text.contains("Harbor Guild"),
            "2-hop neighbor pulled without keyword match"
        );
        let trace = ctx.activation_trace.expect("trace present");
        let dock_hop = trace
            .iter()
            .find(|t| t.entry_id == "kb_dock" && t.accepted)
            .expect("Dawn Dock hop row");
        assert_eq!(dock_hop.hop_origin_entry_id.as_deref(), Some("kb_harbor"));
        assert_eq!(dock_hop.hop_depth, Some(1));
        let guild_hop = trace
            .iter()
            .find(|t| t.entry_id == "kb_guild" && t.accepted)
            .expect("Harbor Guild hop row");
        assert_eq!(guild_hop.hop_origin_entry_id.as_deref(), Some("kb_dock"));
        assert_eq!(guild_hop.hop_depth, Some(2));
    }

    #[tokio::test]
    async fn activation_hops_without_edges_is_p0_only() {
        let stores = TestStores::new();
        seed_hop_fixture(&stores).await;

        let request = MomentRequest::new(stage0_with("A king rules the land.")).with_world("wld_1");
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.expect("world_kb must be present");
        assert!(kb_text.contains("Harbor"), "primary hit present");
        assert!(!kb_text.contains("Dawn Dock"), "no edges ⇒ no hop pull");
        assert!(!kb_text.contains("Harbor Guild"), "no edges ⇒ no hop pull");
    }

    #[tokio::test]
    async fn activation_hops_off_switch_returns_all_entries_no_hop() {
        let stores = TestStores::new();
        seed_hop_fixture(&stores).await;

        let request = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_activation_enabled(false)
            .with_hop_edges(hop_fixture_edges());
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.expect("world_kb must be present");
        assert!(kb_text.contains("Harbor"));
        assert!(kb_text.contains("Dawn Dock"), "off-switch: all entries");
        assert!(kb_text.contains("Harbor Guild"), "off-switch: all entries");
        assert!(
            ctx.activation_trace.is_none(),
            "off-switch: no activation trace at all"
        );
    }

    #[tokio::test]
    async fn activation_hops_neutral_only_byte_equivalent() {
        let stores = TestStores::new();
        for (name, id) in [("Hero", "kb_n1"), ("Castle", "kb_n2")] {
            stores
                .kb
                .insert_knowledge_entry(kb_entry_with_modules(
                    "wld_1",
                    nexus_contracts::BlockType::Scene,
                    name,
                    id,
                    None,
                ))
                .await
                .unwrap();
        }

        let request_plain = MomentRequest::new(stage0_with("Any text.")).with_world("wld_1");
        let ctx_plain = assemble_moment(&request_plain, &stores.narrative, &stores.kb).await;

        let request_edges = MomentRequest::new(stage0_with("Any text."))
            .with_world("wld_1")
            .with_hop_edges(hop_fixture_edges());
        let ctx_edges = assemble_moment(&request_edges, &stores.narrative, &stores.kb).await;

        assert_eq!(
            ctx_edges.world_kb, ctx_plain.world_kb,
            "neutral-only World: hop edges must not change assembled output bytes"
        );
        let trace_edges = ctx_edges
            .activation_trace
            .as_ref()
            .map(|t| serde_json::to_string(t).expect("trace serializes"));
        let trace_plain = ctx_plain
            .activation_trace
            .as_ref()
            .map(|t| serde_json::to_string(t).expect("trace serializes"));
        assert_eq!(
            trace_edges, trace_plain,
            "neutral-only World: trace identical (no hop rows)"
        );
    }

    // ── V1.149 P1: hop budget (spec Q1 — AC-I2 #4, MCA half) ──────────

    #[test]
    fn hop_budget_personality_reservation_can_zero_the_budget() {
        // AC-I2 #4: personality is reserved FIRST (never truncated), so a
        // personality section that alone exceeds max_chars leaves zero hop
        // budget — a large caller cap cannot override the reservation.
        let stage0 = stage0_with(&"P".repeat(200)); // section ≈ 219 chars
        let request = MomentRequest::new(stage0.clone())
            .with_max_tokens(50) // max_chars 200 < personality section
            .with_hop_max_tokens(1000);
        assert_eq!(
            hop_budget_tokens(&request, &stage0.assemble(), None, None),
            Some(0)
        );
    }

    #[test]
    fn hop_budget_caller_cap_bounds_the_remainder() {
        let stage0 = stage0_with("small");
        let request = MomentRequest::new(stage0.clone())
            .with_max_tokens(1000) // remainder ≈ 994 tokens
            .with_hop_max_tokens(7);
        assert_eq!(
            hop_budget_tokens(&request, &stage0.assemble(), None, None),
            Some(7)
        );
    }

    #[test]
    fn hop_budget_no_max_tokens_passes_through_caller_cap() {
        let stage0 = stage0_with("Any");
        let capped = MomentRequest::new(stage0.clone()).with_hop_max_tokens(9);
        assert_eq!(
            hop_budget_tokens(&capped, &stage0.assemble(), None, None),
            Some(9)
        );
        let uncapped = MomentRequest::new(stage0.clone());
        assert_eq!(
            hop_budget_tokens(&uncapped, &stage0.assemble(), None, None),
            None
        );
    }

    #[test]
    fn hop_budget_subtracts_world_state_and_timeline() {
        let stage0 = stage0_with("A king rules the land.");
        let assembled = stage0.assemble();
        let section_chars = {
            let start = assembled
                .find(STAGE0_PERSONALITY_START)
                .expect("start token")
                + STAGE0_PERSONALITY_START.len();
            let end = assembled.find(STAGE0_PERSONALITY_END).expect("end token");
            assembled[start..end].chars().count()
        };
        let ws = "ws";
        let tl = "tl";
        let request = MomentRequest::new(stage0).with_max_tokens(100); // 400 chars
        let budget = hop_budget_tokens(&request, &assembled, Some(ws), Some(tl));
        let expected = (400 - section_chars - ws.chars().count() - tl.chars().count()) / 4;
        assert_eq!(budget, Some(expected));
    }

    #[tokio::test]
    async fn activation_hops_tight_budget_keeps_personality_and_gates_pulls() {
        // AC-I2 #4 end-to-end: with `max_tokens` set, the hop budget is the
        // cross-domain remainder AFTER reserving personality (never
        // truncated), and the engine stops pulling when the remainder is
        // exhausted.
        //
        // Arithmetic (spec Q1): personality section = "\n## Personality\n\n"
        // + "A king rules the land." (21 chars) + "\n\n" = 40 chars.
        // max_tokens 14 ⇒ max_chars 56 ⇒ hop budget (56 − 40) / 4 = 4. The
        // engine reserves Harbor's primary-matched estimate (5/4 = 1) ⇒ 3
        // left. Dawn Dock (9/4 = 2) fits ⇒ pulled; Harbor Guild (12/4 = 3)
        // exceeds ⇒ skipped.
        let stores = TestStores::new();
        seed_hop_fixture(&stores).await;

        let request = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_max_tokens(14)
            .with_hop_edges(hop_fixture_edges());
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;

        assert!(ctx.stage0_context.contains("A king rules the land."));
        assert!(ctx.stage0_context.contains("## Personality"));

        let trace = ctx.activation_trace.expect("trace present");
        assert!(trace.iter().any(|t| t.entry_id == "kb_dock" && t.accepted));
        assert!(trace
            .iter()
            .any(|t| t.entry_id == "kb_guild" && !t.accepted));
        assert!(!trace.iter().any(|t| t.entry_id == "kb_guild" && t.accepted));
    }

    #[test]
    fn mind_input_applies_fixed_bounds_deterministically() {
        let long_soul = "x".repeat(CHARACTER_MIND_MAX_SOUL_CHARS + 500);
        let wide_soul = "é".repeat(CHARACTER_MIND_MAX_SOUL_CHARS + 3);
        let astral_soul = "🜂".repeat(CHARACTER_MIND_MAX_SOUL_CHARS + 3);
        let entries: Vec<String> = (0..(CHARACTER_MIND_MAX_MEMORY_ENTRIES + 7))
            .map(|i| {
                format!(
                    "entry {i} {}",
                    "y".repeat(CHARACTER_MIND_MAX_ENTRY_CHARS + 100)
                )
            })
            .collect();

        let mind = CharacterMindInput::new(Some(long_soul), entries);
        assert_eq!(
            mind.soul.as_ref().unwrap().chars().count(),
            CHARACTER_MIND_MAX_SOUL_CHARS,
            "truncation keeps the scalar bound (ellipsis reserved inside the cap)"
        );
        assert!(mind.soul.as_ref().unwrap().ends_with('…'));
        assert_eq!(
            mind.memory.len(),
            CHARACTER_MIND_MAX_MEMORY_ENTRIES,
            "entry cap applies"
        );
        let last = mind.memory.last().unwrap();
        assert_eq!(
            last.chars().count(),
            CHARACTER_MIND_MAX_ENTRY_CHARS,
            "each memory line is capped at the scalar bound"
        );
        assert!(last.ends_with('…'));

        let mind = CharacterMindInput::new(Some(wide_soul), vec![]);
        let wide = mind.soul.as_ref().unwrap();
        assert_eq!(wide.chars().count(), CHARACTER_MIND_MAX_SOUL_CHARS);
        assert!(wide.ends_with('…'));
        assert!(wide.is_char_boundary(wide.len()));

        let mind = CharacterMindInput::new(Some(astral_soul), vec![]);
        let astral = mind.soul.as_ref().unwrap();
        assert_eq!(astral.chars().count(), CHARACTER_MIND_MAX_SOUL_CHARS);
        assert!(astral.ends_with('…'));
        assert!(astral.is_char_boundary(astral.len()));

        let empty = CharacterMindInput::default();
        assert!(empty.is_empty());
        let filled = CharacterMindInput::new(Some("soul".to_string()), vec!["m1".to_string()]);
        assert!(!filled.is_empty());
    }

    #[test]
    fn render_mind_slots_bounded_and_ordered_with_empty_tom() {
        let mind = CharacterMindInput::new(
            Some("# Ava\nSOUL body".to_string()),
            vec!["- m1".to_string(), "- m2".to_string()],
        );
        let rendered = render_character_mind_headings(&mind);
        assert!(rendered.starts_with("## Character SOUL\n\n"));
        assert!(rendered.contains("# Ava\nSOUL body\n"));
        assert!(rendered.contains("## Character Memory\n\n- m1\n- m2\n"));
        assert!(rendered.contains("## Character ToM — L1\n\n## Character ToM — L2\n"));
        let soul_pos = rendered.find("## Character SOUL").unwrap();
        let mem_pos = rendered.find("## Character Memory").unwrap();
        let tom1 = rendered.find("## Character ToM — L1").unwrap();
        assert!(soul_pos < mem_pos && mem_pos < tom1);
        assert!(!rendered.contains("ToM — L1\n\nsome L1"));
        assert!(!rendered.contains("ToM — L2\n\nsome L2"));
    }

    #[test]
    fn render_mind_slots_fills_tom_l1_before_l2() {
        let mind = CharacterMindInput::new(None, vec![])
            .with_tom(vec!["- L1 line".to_string()], vec!["- L2 line".to_string()]);
        let rendered = render_character_mind_headings(&mind);
        assert!(rendered.contains(
            "## Character ToM — L1

- L1 line
"
        ));
        assert!(rendered.contains(
            "## Character ToM — L2

- L2 line
"
        ));
        let l1 = rendered.find("## Character ToM — L1").unwrap();
        let l2 = rendered.find("## Character ToM — L2").unwrap();
        assert!(l1 < l2);
    }

    #[tokio::test]
    async fn character_mind_slots_fill_only_when_projected() {
        let stores = TestStores::new();
        let allowed = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_1",
            nexus_contracts::BlockType::Character,
            "AdmittedAda",
        );
        let request = MomentRequest::new(Stage0Assembly {
            user_prompt: "Act.".to_string(),
            personality: "Creator SOUL must not leak.".to_string(),
            ..Stage0Assembly::default()
        })
        .with_world("wld_1")
        .with_actor(MomentActorContext::character(
            CharacterViewInput::from_entries(vec![allowed.clone()]),
        ));
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let empty_full = ctx.to_full_context();
        assert!(empty_full.contains("## Character SOUL\n\n## Character Memory\n\n"));

        let projected = CharacterMindInput::new(
            Some("# Ava\nSOUL".to_string()),
            vec![
                "- SHAREDMEMORYMARKER".to_string(),
                "- LOCALMEMORYMARKER".to_string(),
            ],
        );
        let request = MomentRequest::new(Stage0Assembly {
            user_prompt: "Act.".to_string(),
            personality: "Creator SOUL must not leak.".to_string(),
            ..Stage0Assembly::default()
        })
        .with_world("wld_1")
        .with_actor(MomentActorContext::character_with_mind(
            CharacterViewInput::from_entries(vec![allowed]),
            projected,
        ));
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let full = ctx.to_full_context();
        assert!(full.contains("# Ava\nSOUL\n"));
        assert!(full.contains("- SHAREDMEMORYMARKER\n- LOCALMEMORYMARKER\n"));
        assert!(full.contains("## Character ToM — L1\n\n## Character ToM — L2\n"));
    }

    #[tokio::test]
    async fn v1191_holder_context_matrix_shared_character_binding_and_private() {
        use nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord;

        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;

        let shared_world = KnowledgeEntryRecord::new("wld_1", BlockType::Character, "SharedHarbor");
        let own_character = KnowledgeEntryRecord::for_character(
            "chr_ada",
            BlockType::Character,
            "CharacterOwnFact",
        );
        let binding_local =
            KnowledgeEntryRecord::for_binding("bnd_ada", BlockType::Scene, "BindingLocalDock");
        let unadmitted_character = KnowledgeEntryRecord::for_character(
            "chr_bea",
            BlockType::Character,
            "OtherCharacterRow",
        );
        let mut other_holder_private =
            KnowledgeEntryRecord::new("wld_1", BlockType::Character, "OtherHolderPrivateRow");
        other_holder_private.holder_entry_id = Some("hld_other".to_string());
        other_holder_private.disclosure =
            Some(nexus_knowledge::world_kb::DISCLOSURE_OWNER_PRIVATE.to_string());

        for row in [
            shared_world.clone(),
            own_character.clone(),
            binding_local.clone(),
            unadmitted_character,
            other_holder_private,
        ] {
            stores.kb.insert_knowledge_entry(row).await.unwrap();
        }

        let request = MomentRequest::new(minimal_stage0())
            .with_world("wld_1")
            .with_actor(MomentActorContext::character(
                CharacterViewInput::from_entries(vec![shared_world, own_character, binding_local]),
            ));
        let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
        let kb_text = ctx.world_kb.expect("admitted snapshot must render");

        assert!(
            kb_text.contains("SharedHarbor"),
            "Character-global shared row stays visible: {kb_text}"
        );
        assert!(
            kb_text.contains("CharacterOwnFact"),
            "own container row: {kb_text}"
        );
        assert!(
            kb_text.contains("BindingLocalDock"),
            "binding-local row: {kb_text}"
        );
        assert!(
            !kb_text.contains("OtherCharacterRow"),
            "another Character's container is never read from the store: {kb_text}"
        );
        assert!(
            !kb_text.contains("OtherHolderPrivateRow"),
            "another holder's private row is never read from the store: {kb_text}"
        );
    }

    /// Fail-closed: an Actor with an empty admitted snapshot emits no
    /// World-KB section even though the store it was handed holds rows —
    /// "missing/incomplete snapshot" never widens into a World query.
    #[tokio::test]
    async fn v1191_holder_context_empty_snapshot_fails_closed() {
        use nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord;

        let stores = TestStores::new();
        seed_world_and_timeline(&stores).await;
        for name in ["StoreRowOne", "StoreRowTwo"] {
            stores
                .kb
                .insert_knowledge_entry(KnowledgeEntryRecord::new(
                    "wld_1",
                    BlockType::Character,
                    name,
                ))
                .await
                .unwrap();
        }

        for actor in [
            MomentActorContext::character(CharacterViewInput::from_entries(Vec::new())),
            MomentActorContext::creator_with_view(CharacterViewInput::from_entries(Vec::new())),
        ] {
            let request = MomentRequest::new(minimal_stage0())
                .with_world("wld_1")
                .with_actor(actor);
            let ctx = assemble_moment(&request, &stores.narrative, &stores.kb).await;
            assert!(
                ctx.world_kb.is_none(),
                "an empty snapshot must not fall back to the store's rows"
            );
            let full = ctx.to_full_context();
            assert!(!full.contains("StoreRowOne") && !full.contains("StoreRowTwo"));
        }
    }

    #[tokio::test]
    async fn exclude_injected_dedups_and_reinjects_stale_revision_activation_on_and_off() {
        use nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord;

        for activation_enabled in [true, false] {
            let stores = TestStores::new();
            let mut alpha = KnowledgeEntryRecord::new("wld_1", BlockType::Character, "Alpha");
            alpha.entry_id = "kb_alpha".to_string();
            alpha.revision = Some(1);

            let mut beta = KnowledgeEntryRecord::new("wld_1", BlockType::Character, "Beta");
            beta.entry_id = "kb_beta".to_string();
            beta.revision = Some(2);

            let mut unversioned =
                KnowledgeEntryRecord::new("wld_1", BlockType::Character, "Unversioned");
            unversioned.entry_id = "kb_unversioned".to_string();
            unversioned.revision = None;

            stores
                .kb
                .insert_knowledge_entry(alpha.clone())
                .await
                .unwrap();
            stores
                .kb
                .insert_knowledge_entry(beta.clone())
                .await
                .unwrap();
            stores.kb.insert_knowledge_entry(unversioned).await.unwrap();

            // Round 1: all three render; only versioned entries populate injected_entries.
            let round1_req = MomentRequest::new(minimal_stage0())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled);
            let round1 = assemble_moment(&round1_req, &stores.narrative, &stores.kb).await;
            let kb1 = round1.world_kb.as_deref().unwrap_or("");
            assert!(
                kb1.contains("Alpha"),
                "activation={activation_enabled}: {kb1}"
            );
            assert!(
                kb1.contains("Beta"),
                "activation={activation_enabled}: {kb1}"
            );
            assert!(
                kb1.contains("Unversioned"),
                "activation={activation_enabled}: {kb1}"
            );
            let mut round1_pairs: Vec<(&str, u64)> = round1
                .injected_entries
                .iter()
                .map(|p| (p.entry_id.as_str(), p.revision))
                .collect();
            round1_pairs.sort_unstable();
            assert_eq!(round1_pairs, vec![("kb_alpha", 1), ("kb_beta", 2)]);
            assert!(
                !round1.to_full_context().contains("injected_entries"),
                "injected_entries must never render into to_full_context()"
            );

            // Round 2: exclude Round 1's injected pairs -> Alpha & Beta excluded, Unversioned kept.
            let round2_req = MomentRequest::new(minimal_stage0())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled)
                .with_exclude_injected(round1.injected_entries.clone());
            let round2 = assemble_moment(&round2_req, &stores.narrative, &stores.kb).await;
            let kb2 = round2.world_kb.as_deref().unwrap_or("");
            assert!(
                !kb2.contains("Alpha"),
                "activation={activation_enabled}: {kb2}"
            );
            assert!(
                !kb2.contains("Beta"),
                "activation={activation_enabled}: {kb2}"
            );
            assert!(
                kb2.contains("Unversioned"),
                "activation={activation_enabled}: {kb2}"
            );
            assert!(round2.injected_entries.is_empty());

            // Round 3: bump Alpha revision 1 -> 2, keep Round 1 exclusions -> Alpha re-injected.
            let mut alpha_v2 = alpha;
            alpha_v2.revision = Some(2);
            let stores_v2 = TestStores::new();
            stores_v2.kb.insert_knowledge_entry(alpha_v2).await.unwrap();
            stores_v2.kb.insert_knowledge_entry(beta).await.unwrap();
            let round3_req = MomentRequest::new(minimal_stage0())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled)
                .with_exclude_injected(round1.injected_entries);
            let round3 = assemble_moment(&round3_req, &stores_v2.narrative, &stores_v2.kb).await;
            let kb3 = round3.world_kb.as_deref().unwrap_or("");
            assert!(
                kb3.contains("Alpha"),
                "activation={activation_enabled}: {kb3}"
            );
            assert!(
                !kb3.contains("Beta"),
                "activation={activation_enabled}: {kb3}"
            );
            let round3_pairs: Vec<(&str, u64)> = round3
                .injected_entries
                .iter()
                .map(|p| (p.entry_id.as_str(), p.revision))
                .collect();
            assert_eq!(round3_pairs, vec![("kb_alpha", 2)]);
        }
    }

    #[tokio::test]
    async fn exclude_injected_omits_truncated_entries_and_reinjects_next_turn() {
        use nexus_knowledge::world_kb::knowledge_entry::{
            KnowledgeEntryBody, KnowledgeEntryRecord,
        };

        for activation_enabled in [true, false] {
            let stores = TestStores::new();

            let mut first = KnowledgeEntryRecord::new("wld_1", BlockType::Character, "First");
            first.entry_id = "kb_first".to_string();
            first.revision = Some(1);
            first.body = Some(KnowledgeEntryBody {
                summary: Some("Short first summary".to_string()),
                ..KnowledgeEntryBody::default()
            });

            let mut second = KnowledgeEntryRecord::new("wld_1", BlockType::Character, "Second");
            second.entry_id = "kb_second".to_string();
            second.revision = Some(1);
            second.body = Some(KnowledgeEntryBody {
                summary: Some("Second entry summary long enough to be dropped".to_string()),
                ..KnowledgeEntryBody::default()
            });

            stores.kb.insert_knowledge_entry(first).await.unwrap();
            stores.kb.insert_knowledge_entry(second).await.unwrap();

            let probe_req = MomentRequest::new(Stage0Assembly::default())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled);
            let probe = assemble_moment(&probe_req, &stores.narrative, &stores.kb).await;
            let probe_kb = probe.world_kb.expect("probe world_kb");
            let mut probe_lines = probe_kb.lines();
            let first_rendered = probe_lines.next().expect("first line").to_string();
            let second_rendered = probe_lines.next().expect("second line").to_string();
            let (kept_id, kept_line, dropped_id, dropped_line) = if first_rendered.contains("First")
            {
                ("kb_first", first_rendered, "kb_second", second_rendered)
            } else {
                ("kb_second", first_rendered, "kb_first", second_rendered)
            };

            // Reserve space so the first rendered entry stays intact and truncation cuts inside the second line.
            let line_drop_chars = kept_line.chars().count() + 10;
            let line_drop_tokens = line_drop_chars.div_ceil(4);
            assert!(
                line_drop_tokens * 4 >= kept_line.chars().count()
                    && line_drop_tokens * 4
                        < kept_line.chars().count() + 1 + dropped_line.chars().count(),
                "test budget must keep first rendered entry intact and cut second"
            );

            let round1_req = MomentRequest::new(Stage0Assembly::default())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled)
                .with_max_tokens(line_drop_tokens);
            let round1 = assemble_moment(&round1_req, &stores.narrative, &stores.kb).await;
            let kb1 = round1.world_kb.as_deref().unwrap_or("");
            assert_eq!(
                kb1, kept_line,
                "activation={activation_enabled}: first rendered entry must remain intact"
            );
            let round1_pairs: Vec<(&str, u64)> = round1
                .injected_entries
                .iter()
                .map(|p| (p.entry_id.as_str(), p.revision))
                .collect();
            assert_eq!(
                round1_pairs,
                vec![(kept_id, 1)],
                "activation={activation_enabled}: dropped entry must not appear in injected_entries"
            );

            // Passing Round 1's injected_entries to an untruncated Round 2 must still render the dropped entry.
            let round2_req = MomentRequest::new(Stage0Assembly::default())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled)
                .with_exclude_injected(round1.injected_entries);
            let round2 = assemble_moment(&round2_req, &stores.narrative, &stores.kb).await;
            let kb2 = round2.world_kb.as_deref().unwrap_or("");
            assert_eq!(
                kb2, dropped_line,
                "activation={activation_enabled}: dropped entry must re-render on Round 2"
            );
            let round2_pairs: Vec<(&str, u64)> = round2
                .injected_entries
                .iter()
                .map(|p| (p.entry_id.as_str(), p.revision))
                .collect();
            assert_eq!(round2_pairs, vec![(dropped_id, 1)]);

            // Mid-entry truncation of the first rendered entry must yield empty injected_entries.
            let mid_tokens = 3; // 12 chars < kept_line length, no newline -> cuts mid-entry
            let mid_req = MomentRequest::new(Stage0Assembly::default())
                .with_world("wld_1")
                .with_activation_enabled(activation_enabled)
                .with_max_tokens(mid_tokens);
            let mid_ctx = assemble_moment(&mid_req, &stores.narrative, &stores.kb).await;
            let mid_kb = mid_ctx.world_kb.as_deref().unwrap_or("");
            assert!(
                !mid_kb.is_empty() && !mid_kb.contains(&kept_line),
                "activation={activation_enabled}: expected mid-entry truncation, got {mid_kb:?}"
            );
            assert!(
                mid_ctx.injected_entries.is_empty(),
                "activation={activation_enabled}: mid-truncated entry must not be reported as injected"
            );
        }
    }

    #[test]
    fn apply_cross_domain_truncation_direct_call_clears_injected_entries_when_truncated() {
        let pair = AssembleExclusionPair {
            entry_id: AssembleExclusionPairEntryId::try_from("kb_1").expect("valid id"),
            revision: 3,
        };
        let mut ctx = MomentContext {
            world_kb: Some("- **Alpha** [Character]: long summary text".to_string()),
            injected_entries: vec![pair.clone()],
            ..MomentContext::default()
        };

        // Untruncated direct call keeps injected_entries.
        ctx.apply_cross_domain_truncation(50);
        assert_eq!(ctx.injected_entries.len(), 1);
        assert_eq!(
            ctx.injected_entries[0].entry_id.as_str(),
            pair.entry_id.as_str()
        );

        // Truncated direct call clears injected_entries conservatively.
        ctx.apply_cross_domain_truncation(4);
        assert!(
            ctx.injected_entries.is_empty(),
            "direct truncation that alters world_kb must clear injected_entries"
        );
    }

    #[tokio::test]
    async fn exclude_injected_runs_before_activation_and_hops() {
        use nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord;

        let stores = TestStores::new();
        let entries = [
            (
                "kb_harbor",
                "Harbor",
                BlockType::Scene,
                serde_json::json!({"activation": {"keys": ["king"], "logic": "and_any"}}),
                1_u64,
            ),
            (
                "kb_dock",
                "Dawn Dock",
                BlockType::Scene,
                serde_json::json!({"activation": {"keys": ["dragon"], "logic": "and_any"}}),
                1_u64,
            ),
            (
                "kb_guild",
                "Harbor Guild",
                BlockType::Organization,
                serde_json::json!({"activation": {"keys": ["elf"], "logic": "and_any"}}),
                1_u64,
            ),
        ];
        for (id, name, block_type, modules, rev) in entries {
            let mut record = KnowledgeEntryRecord::new("wld_1", block_type, name);
            record.entry_id = id.to_string();
            record.modules = Some(modules);
            record.revision = Some(rev);
            stores.kb.insert_knowledge_entry(record).await.unwrap();
        }

        // Excluding the 1-hop neighbor (kb_dock) keeps it out of
        // activation_trace, slot_map, and world_kb (even though it remains
        // traversal-only for deeper hops), while primary kb_harbor still fires.
        // Excluding every candidate below still short-circuits to None.
        let excl_dock = AssembleExclusionPair {
            entry_id: AssembleExclusionPairEntryId::try_from("kb_dock").expect("valid id"),
            revision: 1,
        };
        let req = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(hop_fixture_edges())
            .with_exclude_injected(vec![excl_dock]);
        let ctx = assemble_moment(&req, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.as_deref().unwrap_or("");
        assert!(
            kb_text.contains("Harbor"),
            "primary hit must stay: {kb_text}"
        );
        assert!(
            !kb_text.contains("Dawn Dock"),
            "excluded hop target must not render: {kb_text}"
        );
        let trace = ctx
            .activation_trace
            .as_ref()
            .expect("activation trace present");
        assert!(
            !trace.iter().any(|row| row.entry_id == "kb_dock"),
            "excluded entry must not appear in activation_trace: {trace:?}"
        );
        assert!(
            trace
                .iter()
                .any(|row| row.entry_id == "kb_harbor" && row.accepted),
            "surviving primary entry must still activate: {trace:?}"
        );
        let slot_map = ctx.slot_map.as_ref().expect("slot_map present");
        assert!(
            !slot_map.iter().any(|row| row.entry_id == "kb_dock"),
            "excluded entry must not appear in slot_map: {slot_map:?}"
        );
        assert!(
            slot_map.iter().any(|row| row.entry_id == "kb_harbor"),
            "surviving primary entry must appear in slot_map: {slot_map:?}"
        );

        // Excluding every candidate short-circuits before activation entirely.
        let all_excluded: Vec<AssembleExclusionPair> = ["kb_harbor", "kb_dock", "kb_guild"]
            .into_iter()
            .map(|id| AssembleExclusionPair {
                entry_id: AssembleExclusionPairEntryId::try_from(id).expect("valid id"),
                revision: 1,
            })
            .collect();
        let req_all = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(hop_fixture_edges())
            .with_exclude_injected(all_excluded);
        let ctx_all = assemble_moment(&req_all, &stores.narrative, &stores.kb).await;
        assert!(ctx_all.world_kb.is_none());
        assert!(ctx_all.activation_trace.is_none());
        assert!(ctx_all.activation_budget.is_none());
        assert!(ctx_all.slot_map.is_none());
        assert!(ctx_all.injected_entries.is_empty());
    }

    fn hop_exclusion_entry(
        id: &str,
        name: &str,
        block_type: BlockType,
        key: &str,
        summary: &str,
        rev: u64,
    ) -> nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord {
        use nexus_knowledge::world_kb::knowledge_entry::{
            KnowledgeEntryBody, KnowledgeEntryRecord,
        };
        let mut record = KnowledgeEntryRecord::new("wld_1", block_type, name);
        record.entry_id = id.to_string();
        record.modules =
            Some(serde_json::json!({"activation": {"keys": [key], "logic": "and_any"}}));
        record.revision = Some(rev);
        record.body = Some(KnowledgeEntryBody {
            summary: Some(summary.to_string()),
            ..KnowledgeEntryBody::default()
        });
        record
    }

    #[tokio::test]
    async fn exclude_injected_preserves_excluded_seed_for_updated_hop_neighbor() {
        let edges = vec![hop_edge("kb_harbor", "kb_dock", "located_in")];
        let seed = |rev_b| {
            let stores = TestStores::new();
            async move {
                stores
                    .kb
                    .insert_knowledge_entry(hop_exclusion_entry(
                        "kb_harbor",
                        "Harbor",
                        BlockType::Scene,
                        "king",
                        "Gate", // 1 token
                        1,
                    ))
                    .await
                    .unwrap();
                stores
                    .kb
                    .insert_knowledge_entry(hop_exclusion_entry(
                        "kb_dock",
                        "Dawn Dock",
                        BlockType::Scene,
                        "dragon",
                        "Dockyard", // 2 tokens
                        rev_b,
                    ))
                    .await
                    .unwrap();
                stores
            }
        };

        // Round 1: inject primary A (kb_harbor, rev 1) and 1-hop B (kb_dock, rev 1).
        let stores1 = seed(1).await;
        let req1 = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(edges.clone())
            .with_hop_max_tokens(10);
        let round1 = assemble_moment(&req1, &stores1.narrative, &stores1.kb).await;
        let mut r1_pairs: Vec<(&str, u64)> = round1
            .injected_entries
            .iter()
            .map(|p| (p.entry_id.as_str(), p.revision))
            .collect();
        r1_pairs.sort_unstable();
        assert_eq!(r1_pairs, vec![("kb_dock", 1), ("kb_harbor", 1)]);

        // Round 2: B bumps to rev 2 while A remains rev 1; pass Round 1 exclusions.
        let stores2 = seed(2).await;

        let req2 = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(edges)
            .with_hop_max_tokens(10)
            .with_exclude_injected(round1.injected_entries);
        let round2 = assemble_moment(&req2, &stores2.narrative, &stores2.kb).await;

        let kb2 = round2.world_kb.as_deref().unwrap_or("");
        assert!(
            !kb2.contains("Harbor"),
            "excluded seed A must not render: {kb2}"
        );
        assert!(
            kb2.contains("Dawn Dock"),
            "updated 1-hop neighbor B must still be reached via A: {kb2}"
        );
        let trace2 = round2
            .activation_trace
            .as_ref()
            .expect("activation trace present");
        assert!(!trace2.iter().any(|row| row.entry_id == "kb_harbor"));
        assert!(trace2
            .iter()
            .any(|row| row.entry_id == "kb_dock" && row.accepted && row.hop_depth == Some(1)));
        let slot_map2 = round2.slot_map.as_ref().expect("slot_map present");
        assert!(!slot_map2.iter().any(|row| row.entry_id == "kb_harbor"));
        assert!(slot_map2.iter().any(|row| row.entry_id == "kb_dock"));
        let r2_pairs: Vec<(&str, u64)> = round2
            .injected_entries
            .iter()
            .map(|p| (p.entry_id.as_str(), p.revision))
            .collect();
        assert_eq!(r2_pairs, vec![("kb_dock", 2)]);
        assert_eq!(
            round2.activation_budget,
            Some(ActivationBudget {
                primary_tokens_est: 0,
                hop_tokens_est: 2,
                cap: Some(10),
                remaining: Some(8),
            })
        );
    }

    #[tokio::test]
    async fn exclude_injected_relays_through_oversized_excluded_hop_node() {
        let stores = TestStores::new();
        stores
            .kb
            .insert_knowledge_entry(hop_exclusion_entry(
                "kb_harbor",
                "Harbor",
                BlockType::Scene,
                "king",
                "Gate", // 1 token
                1,
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(hop_exclusion_entry(
                "kb_dock",
                "Dawn Dock",
                BlockType::Scene,
                "dragon",
                &"y".repeat(200), // 50 tokens > hop_max_tokens 10
                1,
            ))
            .await
            .unwrap();
        stores
            .kb
            .insert_knowledge_entry(hop_exclusion_entry(
                "kb_guild",
                "Harbor Guild",
                BlockType::Organization,
                "elf",
                "Guildhall", // 2 tokens
                2,
            ))
            .await
            .unwrap();

        let excluded: Vec<AssembleExclusionPair> = ["kb_harbor", "kb_dock", "kb_guild"]
            .into_iter()
            .map(|id| AssembleExclusionPair {
                entry_id: AssembleExclusionPairEntryId::try_from(id).expect("valid id"),
                revision: 1,
            })
            .collect();

        let req = MomentRequest::new(stage0_with("A king rules the land."))
            .with_world("wld_1")
            .with_hop_edges(hop_fixture_edges())
            .with_hop_max_tokens(10)
            .with_exclude_injected(excluded);
        let ctx = assemble_moment(&req, &stores.narrative, &stores.kb).await;

        let kb_text = ctx.world_kb.as_deref().unwrap_or("");
        assert!(
            kb_text.contains("Harbor Guild"),
            "updated 2-hop target C must render: {kb_text}"
        );
        assert!(
            !kb_text.contains("Dawn Dock"),
            "excluded relay B must not render: {kb_text}"
        );
        assert!(
            !kb_text.contains("Harbor\n") && !kb_text.contains("**Harbor**"),
            "excluded seed A must not render: {kb_text}"
        );
        let trace = ctx
            .activation_trace
            .as_ref()
            .expect("activation trace present");
        assert!(!trace.iter().any(|row| row.entry_id == "kb_dock"));
        assert!(!trace.iter().any(|row| row.entry_id == "kb_harbor"));
        assert!(trace.iter().any(|row| {
            row.entry_id == "kb_guild"
                && row.accepted
                && row.hop_depth == Some(2)
                && row.hop_origin_entry_id.as_deref() == Some("kb_dock")
        }));
        let slot_map = ctx.slot_map.as_ref().expect("slot_map present");
        assert!(!slot_map.iter().any(|row| row.entry_id == "kb_dock"));
        assert!(!slot_map.iter().any(|row| row.entry_id == "kb_harbor"));
        assert!(slot_map.iter().any(|row| row.entry_id == "kb_guild"));
        let pairs: Vec<(&str, u64)> = ctx
            .injected_entries
            .iter()
            .map(|p| (p.entry_id.as_str(), p.revision))
            .collect();
        assert_eq!(pairs, vec![("kb_guild", 2)]);
        assert_eq!(
            ctx.activation_budget,
            Some(ActivationBudget {
                primary_tokens_est: 0,
                hop_tokens_est: 2,
                cap: Some(10),
                remaining: Some(8),
            })
        );
    }
}
