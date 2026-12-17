//! T11 seam-detection suite (task 0010-T11, brief §2.2): the PURE
//! candidate fns in [`serious_tavern::chapters::seams`] over injected
//! data — no store, no I/O, no wall clock (D4). Every test constructs
//! its inputs as plain data (snapshots + [`ChronicleRecord`] fixtures),
//! which IS the purity proof (test (e)): if a fn needed the store, it
//! could not run here.
//!
//! Coverage per the ticket:
//! - (a) arc resolution: event inside window → candidate; outside →
//!   none; window boundaries (open_day / current_day) INCLUSIVE.
//! - (b) arc resolution gates: Resolved-without-event → none;
//!   non-Resolved never fires; wrong rtype/token/payload → none.
//! - (c) term-end: last-festival-of-year default (D2) on a synthetic
//!   calendar, deterministic (run 2x), policy override honored.
//! - (d) thread clusters (D3): 1 completion → none, 2 → yes,
//!   out-of-window events excluded even when ≥2 Complete; the N=2
//!   threshold constant is pinned.
//! - (e) purity: empty inputs yield empty, `SeamCandidate` is plain
//!   data constructible without a store.

use serde_json::json;

use serious_tavern::arcs::ArcStatus;
use serious_tavern::calendar::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
use serious_tavern::chapters::{
    ArcSnapshot, DayWindow, SeamCandidate, SeamTrigger, THREAD_CLUSTER_MIN, ThreadSnapshot,
    arc_resolution, default_term_end_days, term_end_days, thread_clusters,
};
use serious_tavern::chronicle::{ChronicleRecord, Provenance};
use serious_tavern::ids::EntityId;
use serious_tavern::threads::ThreadStatus;
use serious_tavern::visibility::Visibility;

// --- fixtures ---------------------------------------------------------------

/// An inclusive day window fixture (the open-chapter window shape:
/// `[open_day, current_day]`).
fn window(from: i64, to: i64) -> DayWindow {
    DayWindow { from, to }
}

/// A grammar-valid [`EntityId`] (parse only; registration-independent —
/// detection never touches a registry).
fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid id")
}

/// A chronicle record fixture with the given identity + payload. Scope
/// is a word-segment string (the §1.2 grammar); visibility/provenance
/// are inert for detection (the fns never read them).
fn record(
    pass: &str,
    step: usize,
    day: i64,
    rtype: &str,
    payload: serde_json::Value,
) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass.to_string(),
        step_seq: step,
        day,
        scope: "town".to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    }
}

/// An `arc.status` event fixture — the T11 §2.1 mutator payload shape
/// verbatim: `{arc_id, from, to}` with status tokens as strings.
fn arc_event(arc: &str, to: &str, day: i64, pass: &str, step: usize) -> ChronicleRecord {
    record(
        pass,
        step,
        day,
        "arc.status",
        json!({ "arc_id": arc, "from": "active", "to": to }),
    )
}

/// A `thread.status` event fixture — same shape: `{thread_id, from, to}`.
fn thread_event(thread: &str, to: &str, day: i64, pass: &str, step: usize) -> ChronicleRecord {
    record(
        pass,
        step,
        day,
        "thread.status",
        json!({ "thread_id": thread, "from": "open", "to": to }),
    )
}

/// A resolved-arc snapshot fixture.
fn resolved_arc(raw: &str) -> ArcSnapshot {
    ArcSnapshot {
        arc_id: eid(raw),
        status: ArcStatus::Resolved,
    }
}

/// A complete-thread snapshot fixture.
fn complete_thread(raw: &str) -> ThreadSnapshot {
    ThreadSnapshot {
        thread_id: eid(raw),
        status: ThreadStatus::Complete,
    }
}

/// A synthetic 2×10 calendar (year length 20) with three festivals:
/// NewYear (1,1), Midyear (1,5), Harvest (2,8). The last festival of
/// the year is Harvest at position (2,8) — year-1 absolute day 17 —
/// so the D2 default convention yields term-end days 17, 37, 57, …
fn synthetic() -> CalendarStructure {
    CalendarStructure {
        name: "Synthetic 2x10".to_string(),
        epochs: vec![EpochDecl {
            name: "Era".to_string(),
            start_day: 0,
        }],
        week_length: 1,
        week_names: vec!["d".to_string()],
        months: vec![
            MonthDecl {
                name: "M1".to_string(),
                length: 10,
            },
            MonthDecl {
                name: "M2".to_string(),
                length: 10,
            },
        ],
        day_label: "day".to_string(),
        festivals: vec![
            FestivalDecl {
                name: "NewYear".to_string(),
                month: 1,
                day: 1,
            },
            FestivalDecl {
                name: "Midyear".to_string(),
                month: 1,
                day: 5,
            },
            FestivalDecl {
                name: "Harvest".to_string(),
                month: 2,
                day: 8,
            },
        ],
    }
}
// --- (a) arc resolution fires on in-window events ---------------------------

#[test]
fn arc_resolution_fires_on_in_window_event() {
    // The open-chapter window [open_day, current_day] = [10, 40]; the
    // resolution event lands at day 20 — strictly inside.
    let arcs = vec![resolved_arc("arc.story.first")];
    let records = vec![arc_event("arc.story.first", "resolved", 20, "p1", 0)];
    let candidates = arc_resolution(&arcs, &records, window(10, 40));
    assert_eq!(candidates.len(), 1, "one candidate per resolved arc");
    let candidate = &candidates[0];
    assert_eq!(candidate.trigger, SeamTrigger::ArcResolved);
    assert_eq!(candidate.entities, vec![eid("arc.story.first")]);
    // Evidence: the record id in the OQ-1 `{pass_id}#{step_seq}` form.
    assert_eq!(candidate.record_ids, vec!["p1#0".to_string()]);
    assert_eq!(candidate.days, vec![20]);
}

#[test]
fn arc_resolution_window_boundaries_are_inclusive() {
    // Both boundary days — the window's `from` (open_day) and `to`
    // (current_day) — count as INSIDE (the chapter_range contract).
    let arcs = vec![resolved_arc("arc.story.first")];
    let at_open = vec![arc_event("arc.story.first", "resolved", 10, "p1", 0)];
    let at_close = vec![arc_event("arc.story.first", "resolved", 40, "p1", 0)];
    assert_eq!(
        arc_resolution(&arcs, &at_open, window(10, 40)).len(),
        1,
        "event on the open_day boundary fires"
    );
    assert_eq!(
        arc_resolution(&arcs, &at_close, window(10, 40)).len(),
        1,
        "event on the current_day boundary fires"
    );
}

#[test]
fn arc_resolution_requires_event_inside_window() {
    // The arc is Resolved and has a resolution event — but the event
    // day is outside [10, 40]. Range-based association only: no
    // membership shortcut.
    let arcs = vec![resolved_arc("arc.story.first")];
    let before = vec![arc_event("arc.story.first", "resolved", 9, "p1", 0)];
    let after = vec![arc_event("arc.story.first", "resolved", 41, "p1", 0)];
    assert!(
        arc_resolution(&arcs, &before, window(10, 40)).is_empty(),
        "event one day before the window never fires"
    );
    assert!(
        arc_resolution(&arcs, &after, window(10, 40)).is_empty(),
        "event one day after the window never fires"
    );
}

// --- (b) arc resolution gates: status + event both required ------------------

#[test]
fn arc_resolution_requires_resolved_status_and_event() {
    // Resolved but NO resolution event at all → nothing (the event is
    // the proof, not the status alone).
    let arcs = vec![resolved_arc("arc.story.first")];
    assert!(
        arc_resolution(&arcs, &[], window(10, 40)).is_empty(),
        "resolved-without-event never fires"
    );
    // Every non-Resolved status with a perfectly-placed in-window
    // event → never fires (the status is the gate).
    for status in [ArcStatus::Proposed, ArcStatus::Active, ArcStatus::Abandoned] {
        let arcs = vec![ArcSnapshot {
            arc_id: eid("arc.story.first"),
            status: status.clone(),
        }];
        let records = vec![arc_event("arc.story.first", "resolved", 20, "p1", 0)];
        assert!(
            arc_resolution(&arcs, &records, window(10, 40)).is_empty(),
            "status {status:?} must never fire the seam"
        );
    }
}

#[test]
fn arc_resolution_ignores_other_rtypes_tokens_and_payloads() {
    let arcs = vec![resolved_arc("arc.story.first")];
    // Wrong rtype (a thread event carrying a resolved token).
    let wrong_rtype = vec![record(
        "p1",
        0,
        20,
        "thread.status",
        json!({ "thread_id": "thread.plot.alpha", "from": "open", "to": "resolved" }),
    )];
    // Right rtype, wrong `to` token (an abandoned transition).
    let wrong_token = vec![arc_event("arc.story.first", "abandoned", 20, "p1", 0)];
    // Right rtype + token, but the payload names a DIFFERENT arc.
    let wrong_arc = vec![arc_event("arc.story.other", "resolved", 20, "p1", 0)];
    // Right rtype + token + arc, but the payload field is malformed.
    let malformed = vec![record("p1", 0, 20, "arc.status", json!({ "arc_id": 7 }))];
    for records in [wrong_rtype, wrong_token, wrong_arc, malformed] {
        assert!(
            arc_resolution(&arcs, &records, window(10, 40)).is_empty(),
            "non-matching evidence must never fire the seam"
        );
    }
}

#[test]
fn arc_resolution_output_is_canonical_and_deterministic() {
    // Two resolved arcs with in-window events, fed in REVERSE entity
    // order. The output must be canonical (sorted by evidence), and
    // identical across two runs (determinism pin: same input ⇒ same
    // output, run 2x).
    let first = resolved_arc("arc.story.first");
    let second = resolved_arc("arc.story.second");
    let records = vec![
        arc_event("arc.story.second", "resolved", 30, "p2", 1),
        arc_event("arc.story.first", "resolved", 20, "p1", 0),
    ];
    let w = window(10, 40);
    let run_a = arc_resolution(&[first.clone(), second.clone()], &records, w);
    let run_b = arc_resolution(&[second, first], &records, w);
    assert_eq!(run_a, run_b, "output is independent of snapshot order");
    assert_eq!(run_a.len(), 2);
    // Canonical order: ascending by first evidence day.
    assert_eq!(run_a[0].entities, vec![eid("arc.story.first")]);
    assert_eq!(run_a[1].entities, vec![eid("arc.story.second")]);
    assert_eq!(run_a[0].days, vec![20]);
    assert_eq!(run_a[1].days, vec![30]);
}

// --- (c) term-end: D2 default convention, determinism, override --------------

#[test]
fn term_end_default_is_last_festival_of_year() {
    // Synthetic 2×10 calendar: last festival = Harvest (month 2, day 8)
    // = year-1 day 17 ⇒ term-end days 17, 37, 57, … (every year_length).
    let structure = synthetic();
    // Window [10, 40] captures 17 and 37 — and nothing else.
    assert_eq!(
        term_end_days(&structure, window(10, 40), default_term_end_days),
        vec![17, 37]
    );
    // Boundary days are INCLUSIVE (the chapter_range contract): a
    // window that starts exactly on a term-end day contains it.
    assert_eq!(
        term_end_days(&structure, window(17, 17), default_term_end_days),
        vec![17]
    );
    assert_eq!(
        term_end_days(&structure, window(37, 37), default_term_end_days),
        vec![37]
    );
    // A window between two term-end days yields nothing; one ending
    // exactly on 57 contains 57 but not 37.
    assert!(term_end_days(&structure, window(18, 36), default_term_end_days).is_empty());
    assert_eq!(
        term_end_days(&structure, window(38, 57), default_term_end_days),
        vec![57]
    );
}

#[test]
fn term_end_is_deterministic_and_override_honored() {
    // Determinism pin: the same injected structure + window, run 2x,
    // yields byte-identical output.
    let structure = synthetic();
    let w = window(0, 100);
    let run_a = term_end_days(&structure, w, default_term_end_days);
    let run_b = term_end_days(&structure, w, default_term_end_days);
    assert_eq!(run_a, run_b, "term-end detection is deterministic");
    assert!(
        !run_a.is_empty(),
        "the synthetic calendar has term-end days"
    );
    assert!(
        run_a.windows(2).all(|pair| pair[1] > pair[0]),
        "output is sorted and deduped"
    );
    // The policy is INJECTABLE: a campaign override (any closure) is
    // honored verbatim, and the seam fn's window filter still applies
    // to whatever the policy returns (100 is out of the window).
    let override_policy = |_: &CalendarStructure, _: DayWindow| vec![5, 100, 5];
    assert_eq!(
        term_end_days(&structure, window(0, 50), override_policy),
        vec![5],
        "override days pass through the window filter, sorted + deduped"
    );
}

#[test]
fn term_end_degenerate_inputs_yield_empty() {
    // No festivals declared → no term-end days (never panic).
    let mut no_festivals = synthetic();
    no_festivals.festivals.clear();
    assert!(term_end_days(&no_festivals, window(0, 100), default_term_end_days).is_empty());
    // A festival position outside the declared months fails the
    // structure-driven conversion → empty, not a panic (the OQ-5
    // conversion surface is total-by-validation).
    let mut out_of_range = synthetic();
    out_of_range.festivals = vec![FestivalDecl {
        name: "Ghost".to_string(),
        month: 99,
        day: 1,
    }];
    assert!(term_end_days(&out_of_range, window(0, 100), default_term_end_days).is_empty());
    // A fully pre-epoch window (negative days) contains no valid Date.
    let structure = synthetic();
    assert!(term_end_days(&structure, window(-50, -1), default_term_end_days).is_empty());
}

// --- (d) thread clusters: D3 threshold + window exclusion --------------------

#[test]
fn thread_cluster_threshold_constant_is_pinned() {
    // D3: N = 2 is PROVISIONAL until §9 defines pacing. Pinned here so
    // any change is a deliberate, recorded act (the ticket requires it).
    assert_eq!(
        THREAD_CLUSTER_MIN, 2,
        "the cluster threshold is pinned at 2"
    );
}

#[test]
fn thread_cluster_needs_two_in_window_completions() {
    let w = window(10, 40);
    // ONE Complete thread with an in-window completion event → below
    // the threshold, no candidate.
    let one = vec![complete_thread("thread.plot.alpha")];
    let one_event = vec![thread_event("thread.plot.alpha", "complete", 20, "p1", 0)];
    assert!(
        thread_clusters(&one, &one_event, w).is_empty(),
        "1 completion < N=2 never fires"
    );
    // TWO Complete threads, both events in-window → ONE aggregate
    // candidate carrying every member + evidence.
    let two = vec![
        complete_thread("thread.plot.beta"),
        complete_thread("thread.plot.alpha"),
    ];
    let two_events = vec![
        thread_event("thread.plot.beta", "complete", 30, "p2", 1),
        thread_event("thread.plot.alpha", "complete", 20, "p1", 0),
    ];
    let candidates = thread_clusters(&two, &two_events, w);
    assert_eq!(candidates.len(), 1, "one aggregate candidate per cluster");
    let candidate = &candidates[0];
    assert_eq!(candidate.trigger, SeamTrigger::ThreadCluster);
    // Entities sorted ascending (canonical), evidence in recall order.
    assert_eq!(
        candidate.entities,
        vec![eid("thread.plot.alpha"), eid("thread.plot.beta")]
    );
    assert_eq!(
        candidate.record_ids,
        vec!["p1#0".to_string(), "p2#1".to_string()]
    );
    assert_eq!(candidate.days, vec![20, 30]);
}

#[test]
fn thread_cluster_excludes_out_of_window_events() {
    // D3 boundary rule: events OUTSIDE the window never count — even
    // with ≥2 Complete threads. Here both threads are Complete with
    // completion events, but both land outside [10, 40].
    let w = window(10, 40);
    let threads = vec![
        complete_thread("thread.plot.alpha"),
        complete_thread("thread.plot.beta"),
    ];
    let records = vec![
        thread_event("thread.plot.alpha", "complete", 9, "p1", 0),
        thread_event("thread.plot.beta", "complete", 41, "p2", 1),
    ];
    assert!(
        thread_clusters(&threads, &records, w).is_empty(),
        "out-of-window completions never join a cluster"
    );
    // Boundary days ARE inside (inclusive): events on `from` and `to`
    // form a valid cluster.
    let boundary = vec![
        thread_event("thread.plot.alpha", "complete", 10, "p1", 0),
        thread_event("thread.plot.beta", "complete", 40, "p2", 1),
    ];
    assert_eq!(
        thread_clusters(&threads, &boundary, w).len(),
        1,
        "boundary-day completions count as inside"
    );
    // Non-Complete statuses never join even with in-window events.
    let mixed = vec![
        complete_thread("thread.plot.alpha"),
        ThreadSnapshot {
            thread_id: eid("thread.plot.beta"),
            status: ThreadStatus::Failed,
        },
    ];
    let mixed_events = vec![
        thread_event("thread.plot.alpha", "complete", 20, "p1", 0),
        thread_event("thread.plot.beta", "complete", 21, "p2", 1),
    ];
    assert!(
        thread_clusters(&mixed, &mixed_events, w).is_empty(),
        "a Failed thread is not a cluster member"
    );
}

// --- (e) purity: plain data in, plain data out; no store anywhere ------------

#[test]
fn detection_is_pure_and_store_free() {
    // Every fn runs on injected plain data alone — no Store, no I/O,
    // no clock (D4). This test IS the proof: it compiles and runs
    // without a store in scope. Empty inputs yield empty outputs
    // (total, never panic).
    let empty: Vec<ChronicleRecord> = Vec::new();
    assert!(arc_resolution(&[], &empty, window(0, 100)).is_empty());
    assert!(thread_clusters(&[], &empty, window(0, 100)).is_empty());
    // Degenerate windows (from > to) contain nothing.
    let arcs = vec![resolved_arc("arc.story.first")];
    let records = vec![arc_event("arc.story.first", "resolved", 5, "p1", 0)];
    assert!(
        arc_resolution(&arcs, &records, window(10, 1)).is_empty(),
        "an inverted window is empty"
    );
    // SeamCandidate is plain data: constructible by hand, no store.
    let hand_made = SeamCandidate {
        trigger: SeamTrigger::TermEnd,
        entities: Vec::new(),
        record_ids: Vec::new(),
        days: vec![17],
    };
    assert_eq!(hand_made.trigger, SeamTrigger::TermEnd);
    assert_eq!(hand_made.days, vec![17]);
    // And the fns are deterministic: same input twice ⇒ same output
    // (run-2x pin, shared with the term-end determinism test).
    let w = window(0, 100);
    assert_eq!(
        arc_resolution(&arcs, &records, w),
        arc_resolution(&arcs, &records, w)
    );
    assert_eq!(
        thread_clusters(&[], &empty, w),
        thread_clusters(&[], &empty, w)
    );
}
