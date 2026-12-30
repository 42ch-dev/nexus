// contract — docs/specs/architecture/spoke-adapter-architecture.md.
//! Narrative Module Pack & `OpenLoop` pure validators re-exported from
//! [`spoke_operations`] and [`spoke_schemas`].
//!
//! # Isolation from DF-77 `crate::pack`
//!
//! This module is strictly separate from [`crate::pack`]:
//!
//! - [`crate::pack`] (DF-77) owns the **lore bundle JSON transport envelope**
//!   (`modules.pack` metadata plus `KnowledgeEntry[]`, `Relation[]`, and
//!   optional `SourceAnchor[]`).
//! - `crate::narrative_module_packs` (this module) owns the **SPOKE Narrative
//!   Module Pack** schema validators and `OpenLoop` lifecycle helpers
//!   (`participant`, `dyadic`, `shared` pack versions, reserved container
//!   metadata, known-slot inventories, slot-item / open-loop validation, and
//!   one-way `OpenLoop` status transitions).
//!
//! Never mix types or validators between the two modules.
//!
//! # Call-boundary invariant
//!
//! Every item in this module is a pure re-export over `spoke_operations` and
//! `spoke_schemas` — zero local branching, zero `SpokeReject` construction, and
//! zero storage or I/O.

pub use spoke_operations::{
    is_open_loop_status_transition, narrative_pack_requirement, narrative_packs_from_manifest,
    transition_open_loop_status, validate_narrative_module, validate_open_loop,
    validate_open_loop_items, validate_slot_item, validate_slot_items, KnownMentalSlots,
    KnownSlotInventory, NarrativeContainerPartition, NarrativeDeclaredPacks, NarrativeModule,
    NarrativeModulePartition, NarrativePackId, NarrativePackRequirement,
    NarrativeValidationContext, OpenLoopRecord, OpenLoopStatus, SlotItemScope, DYADIC_PACK_VERSION,
    DYADIC_RESERVED_METADATA, NARRATIVE_PACK_IDS, NARRATIVE_PACK_INVENTORY,
    PARTICIPANT_PACK_VERSION, PARTICIPANT_RESERVED_METADATA, SHARED_PACK_VERSION,
    SHARED_RESERVED_METADATA,
};
pub use spoke_schemas::{DyadicOpenLoop, OpenLoop, Timestamp};
