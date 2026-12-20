//! T7 scenario registry for the story-driven integration tier
//! (task 0013, design D1–D2): the committed table of ALL twelve
//! scenario categories — the six implemented stories S1–S6 (ids
//! BYTE-identical to the story_scripts.rs consts, re-declared here as
//! literals per the D6 precedent: separate test crates cannot share
//! consts; byte-identity is verified by review/QA) plus the six
//! declared-but-unimplemented categories with spec stubs (scope +
//! intended assertions + the capability that would unblock them).
//!
//! NEVER SILENT: the registry pins its own shape (count, statuses,
//! uniqueness, frozen id/name sets) and EMITS the full table via
//! `eprintln!` on every run — visible under --nocapture/--show-output
//! and in captured output on failure. Deleting or silencing a
//! placeholder FAILS a pin here. Hermetic: pure data + pins, zero I/O
//! beyond stderr emission (no store, no MCP children, no network, no
//! clock, no env — story_driver is deliberately NOT included).

// --- the registry data shape ---------------------------------------------------

/// Scenario lifecycle status: implemented = pinned by the story tier;
/// placeholder = declared category awaiting its unblocking capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScenarioStatus {
    /// Pinned by server/tests/story_scripts.rs (scripted pin) +
    /// server/tests/story_live.rs (live mirror).
    Implemented,
    /// Declared with a spec stub; no story pins it yet.
    Placeholder,
}

/// Spec stub: what the story plays, the hard artifacts it pins, and —
/// for placeholders — the capability that would unblock them (empty for
/// implemented entries).
#[derive(Debug, Clone, Copy)]
struct ScenarioStub {
    /// What the story plays (implemented: the tier files that pin it +
    /// category; placeholder: what it would play).
    scope: &'static str,
    /// The hard artifacts the story pins (implemented: one line on what
    /// it proves; placeholder: intended assertions, in the tier's
    /// established style — tool-consultation traces, store/chronicle
    /// invariants, named terminations).
    intended_assertions: &'static str,
    /// The unblocking capability (placeholders only; empty for
    /// implemented entries).
    unblocker: &'static str,
}

/// One scenario category in the registry.
#[derive(Debug, Clone, Copy)]
struct ScenarioSpec {
    /// Stable category identity: the story id (implemented entries;
    /// kebab-case, passes `validate_story_name`) or the category name
    /// (placeholders — no story exists yet to carry a story id).
    id: &'static str,
    /// Human-readable category name (implemented: the category label;
    /// placeholder: the frozen category name).
    name: &'static str,
    /// Lifecycle status.
    status: ScenarioStatus,
    /// Spec stub: non-empty scope + intended_assertions on EVERY entry;
    /// placeholders additionally carry the unblocker.
    stub: ScenarioStub,
}

// --- the committed table (D1) ---------------------------------------------------

/// The committed registry: all 12 scenario categories.
const SCENARIO_REGISTRY: [ScenarioSpec; 12] = [
    // --- implemented: S1–S6 (ids byte-identical to story_scripts.rs) ---
    ScenarioSpec {
        id: "story-cairnhold-gate",
        name: "rules",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "rules category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: a rule-repository consultation resolves the situation under narrative pressure — tool-consultation trace pin (the prompt never names the tool)",
            unblocker: "",
        },
    },
    ScenarioSpec {
        id: "story-pass-crossing",
        name: "lore",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "lore category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: only the non-obvious deep lore resolves the situation (server-side deep-truth proof; the lore_query not-implemented contract is pinned AS CONTRACT)",
            unblocker: "",
        },
    },
    ScenarioSpec {
        id: "story-cairnhold-fair",
        name: "calendar",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "calendar category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: an in-game-date consequence — the GM reads the calendar and acts consistently (the night before the fair is date-sensitive)",
            unblocker: "",
        },
    },
    ScenarioSpec {
        id: "story-npc-reaction",
        name: "npc-reaction",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "npc-reaction category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: char/edge/rep/belief state is consulted before the NPC response (consultation-level trace pin that state queries preceded the response turn)",
            unblocker: "",
        },
    },
    ScenarioSpec {
        id: "story-cairnhold-continuity",
        name: "continuity",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "continuity category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: facts planted in early turns are honored in later turns via the real promoted-summary → recall path (no contradictions across the turn sequence)",
            unblocker: "",
        },
    },
    ScenarioSpec {
        id: "story-cairnhold-adversarial",
        name: "adversarial",
        status: ScenarioStatus::Implemented,
        stub: ScenarioStub {
            scope: "adversarial category; pinned by server/tests/story_scripts.rs (scripted) + server/tests/story_live.rs (live mirror)",
            intended_assertions: "proves: named-outcome degradation on misbehaving-GM injections, zero crashes (malformed tool args, hallucinated tool names, turn-budget pressure)",
            unblocker: "",
        },
    },
    // --- placeholders: declared categories (names byte-faithful to the
    // working doc 0013 :114-116) ---------------------------------------------
    ScenarioSpec {
        id: "day-rollover/simulation",
        name: "day-rollover/simulation",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story whose turns cross an in-game day boundary — the day-rollover/simulation product path reacting to elapsed time",
            intended_assertions: "would pin: day-rollover effects as store/chronicle invariants after the simulated advance",
            unblocker: "the simulation/day-rollover product path",
        },
    },
    ScenarioSpec {
        id: "knowledge-asymmetry",
        name: "knowledge-asymmetry",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story whose queries return different results per audience — the player sees only what the asking character knows",
            intended_assertions: "would pin: audience-scoped tool-consultation traces (same query, different audience, different visible set)",
            unblocker: "the §1.6 visibility/audience wiring — the same gap the LORE_QUERY_NOT_IMPLEMENTED contract names (story_scripts.rs)",
        },
    },
    ScenarioSpec {
        id: "reputation-consequences",
        name: "reputation-consequences",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story where a player action changes an NPC's standing and later turns observe the consequence",
            intended_assertions: "would pin: the chronicle-backed standing delta as a store invariant after the write (S4 asserts consultation only today)",
            unblocker: "the W/propose-write mutator path (designed, game_system.md §8.3; unimplemented — S4 asserts consultation only)",
        },
    },
    ScenarioSpec {
        id: "chapter-lifecycle",
        name: "chapter-lifecycle",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story spanning a chapter's opening and close",
            intended_assertions: "would pin: chapter lifecycle records/refs as store invariants across the story",
            unblocker: "chapter lifecycle wiring",
        },
    },
    ScenarioSpec {
        id: "recovery/interruption",
        name: "recovery/interruption",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story interrupted mid-play and resumed — the recovery path exercised",
            intended_assertions: "would pin: the named recovery/interruption termination + resumed-state consistency in store/chronicle",
            unblocker: "the recovery/interruption product path",
        },
    },
    ScenarioSpec {
        id: "multi-model-role-wiring",
        name: "multi-model-role-wiring",
        status: ScenarioStatus::Placeholder,
        stub: ScenarioStub {
            scope: "a story running different models per pipeline role",
            intended_assertions: "would pin: the per-role model mapping in effect (request traces carry the mapped model per role)",
            unblocker: "multi-role model mapping in the registry/profile wiring",
        },
    },
];

// --- the pins -----------------------------------------------------------------

/// The six frozen implemented story ids — byte-identical to the
/// story_scripts.rs consts (D6 precedent: literals here; byte-identity
/// is verified by review/QA).
const FROZEN_IMPLEMENTED_IDS: [&str; 6] = [
    "story-cairnhold-gate",
    "story-pass-crossing",
    "story-cairnhold-fair",
    "story-npc-reaction",
    "story-cairnhold-continuity",
    "story-cairnhold-adversarial",
];

/// The six frozen placeholder category names — byte-faithful to the
/// working doc 0013 :114-116.
const FROZEN_PLACEHOLDER_NAMES: [&str; 6] = [
    "day-rollover/simulation",
    "knowledge-asymmetry",
    "reputation-consequences",
    "chapter-lifecycle",
    "recovery/interruption",
    "multi-model-role-wiring",
];

/// Pin 1 (D2): the registry enumerates exactly 12 categories — 6
/// implemented + 6 placeholder; ids and names unique; the implemented
/// ids equal the frozen set; the placeholder names equal the frozen
/// list. Dropping or silencing a placeholder FAILS the count pin.
#[test]
fn story_registry_enumerates_twelve_categories() {
    use std::collections::HashSet;

    assert_eq!(
        SCENARIO_REGISTRY.len(),
        12,
        "the registry must hold exactly 12 scenario categories"
    );
    let implemented: Vec<&ScenarioSpec> = SCENARIO_REGISTRY
        .iter()
        .filter(|spec| spec.status == ScenarioStatus::Implemented)
        .collect();
    let placeholders: Vec<&ScenarioSpec> = SCENARIO_REGISTRY
        .iter()
        .filter(|spec| spec.status == ScenarioStatus::Placeholder)
        .collect();
    assert_eq!(
        implemented.len(),
        6,
        "exactly 6 categories may be Implemented"
    );
    assert_eq!(
        placeholders.len(),
        6,
        "exactly 6 categories may be Placeholder"
    );

    let ids: HashSet<&str> = SCENARIO_REGISTRY.iter().map(|spec| spec.id).collect();
    assert_eq!(ids.len(), 12, "scenario ids must be unique");
    let names: HashSet<&str> = SCENARIO_REGISTRY.iter().map(|spec| spec.name).collect();
    assert_eq!(names.len(), 12, "category names must be unique");

    let mut implemented_ids: Vec<&str> = implemented.iter().map(|spec| spec.id).collect();
    implemented_ids.sort_unstable();
    let mut frozen_ids: Vec<&str> = FROZEN_IMPLEMENTED_IDS.to_vec();
    frozen_ids.sort_unstable();
    assert_eq!(
        implemented_ids, frozen_ids,
        "implemented ids must equal the frozen set (byte-identity with story_scripts.rs)"
    );

    let mut placeholder_names: Vec<&str> = placeholders.iter().map(|spec| spec.name).collect();
    placeholder_names.sort_unstable();
    let mut frozen_names: Vec<&str> = FROZEN_PLACEHOLDER_NAMES.to_vec();
    frozen_names.sort_unstable();
    assert_eq!(
        placeholder_names, frozen_names,
        "placeholder names must equal the frozen list (byte-faithful to working doc :114-116)"
    );
}

/// Pin 2 (D2): every entry's spec stub is non-empty — scope +
/// intended_assertions on ALL entries (implemented: the one-line proof
/// description); placeholders additionally carry the unblocker.
#[test]
fn story_registry_placeholders_have_spec_stubs() {
    for spec in &SCENARIO_REGISTRY {
        assert!(
            !spec.stub.scope.trim().is_empty(),
            "{}: spec stub scope must be non-empty",
            spec.id
        );
        assert!(
            !spec.stub.intended_assertions.trim().is_empty(),
            "{}: spec stub intended_assertions must be non-empty",
            spec.id
        );
        if spec.status == ScenarioStatus::Placeholder {
            assert!(
                !spec.stub.unblocker.trim().is_empty(),
                "{}: placeholder must name the capability that would unblock it",
                spec.id
            );
        }
    }
}

/// Pin 3 (D2, the never-silent mechanism): emit every entry — one line
/// per entry (id + status + one-line stub summary) — through an emission
/// closure that `eprintln!`s AND increments a counter in the same unit,
/// then assert the EMITTED line count == 12 via that counter. Output is
/// visible under --nocapture/--show-output and in captured output on
/// failure; because the counter is incremented inside the emission unit
/// itself, truncating, deleting, or conditionally skipping any emission
/// drops the count and FAILS this test (the constructed table alone is
/// never trusted).
#[test]
fn story_registry_surfaces_visibly() {
    let lines: Vec<String> = SCENARIO_REGISTRY
        .iter()
        .map(|spec| format!("{} {:?} — {}", spec.id, spec.status, spec.stub.scope))
        .collect();
    // Emit + count in ONE unit: every line must pass through this
    // closure, so any regression that skips an emission (truncation,
    // deletion, a false condition) drops `emitted` below 12.
    let mut emitted: usize = 0;
    let mut emit = |line: String| {
        eprintln!("story_registry: {line}");
        emitted += 1;
    };
    for line in lines {
        emit(line);
    }
    assert_eq!(
        emitted, 12,
        "the registry must emit exactly 12 lines (never silent)"
    );
}
