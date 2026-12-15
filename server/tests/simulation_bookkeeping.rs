//! 0010-T6 integration suite: the bookkeeping PURE planners (design
//! brief §5 test 1 — store-free: `BookkeepingInput` is constructed
//! directly; no TempStore, no wall clock, no network). Pins: the §3.3
//! completion trigger matrix (all conditions ∧ clock full fires; partial
//! clock doesn't; `clock_size == 0` ⇒ objective-only completion), the
//! `Pred` ⇒ `completion_blocked_unverifiable` note (never auto-completes),
//! the Overdue boundary (deadline day itself = OnTrack — the planner
//! honors the precomputed status), the OQ-3 failure proposal iff Overdue ∧
//! `filled == 0`, the §3.6 due-flag window boundary (`day_before`
//! excluded, `day_after` included), the protected-deadline marker,
//! input-order independence (reversed thread vecs ⇒ identical reports),
//! and the empty-window ⇒ empty item lists invariant.

use std::collections::BTreeSet;

use serious_tavern::calendar::Date;
use serious_tavern::ids::EntityId;
use serious_tavern::simulation::{
    BookkeepingInput, DeadlineClockItemKind, DeadlineClockReport, ObligationItemKind,
    ObligationReport, ThreadState, WindowIncrement, is_obligation_thread, plan_deadlines_clocks,
    plan_obligations,
};
use serious_tavern::threads::{
    ClockView, DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline, ThreadStatus,
};
use serious_tavern::visibility::Visibility;

// --- fixtures (pure data; EntityId::parse is grammar-only, no store) ----

fn ent(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid fixture id")
}

fn thread(
    raw: &str,
    objective: Vec<ObjectiveCondition>,
    clock_size: i64,
    deadline: Option<ThreadDeadline>,
) -> Thread {
    Thread {
        id: ent(raw),
        status: ThreadStatus::Open,
        objective,
        giver: ent("char.giver.one"),
        participants: Vec::new(),
        clock_size,
        deadline,
        visibility: Visibility::Gm,
    }
}

fn state(
    thread: Thread,
    filled: i64,
    deadline: Option<DeadlineStatus>,
    effective_day: Option<i64>,
) -> ThreadState {
    let size = thread.clock_size;
    ThreadState {
        clock: ClockView {
            size,
            filled,
            segments: Vec::new(),
        },
        deadline,
        deadline_effective_day: effective_day,
        thread,
    }
}

fn chronicle(pass: &str, seq: i64) -> ObjectiveCondition {
    ObjectiveCondition::Chronicle {
        pass_id: pass.to_string(),
        step_seq: seq,
    }
}

fn pred(raw: &str) -> ObjectiveCondition {
    ObjectiveCondition::Pred(ent(raw))
}

fn keys(pairs: &[(&str, i64)]) -> BTreeSet<(String, i64)> {
    pairs
        .iter()
        .map(|(pass, seq)| ((*pass).to_string(), *seq))
        .collect()
}

fn input<'a>(
    day_before: i64,
    day_after: i64,
    threads: &'a [ThreadState],
    chronicle_keys: &'a BTreeSet<(String, i64)>,
    player_agreed_events: &'a BTreeSet<EntityId>,
) -> BookkeepingInput<'a> {
    BookkeepingInput {
        day_before,
        day_after,
        event_ids: &[],
        threads,
        window_increments: &[],
        chronicle_keys,
        player_agreed_events,
    }
}

fn deadline_kinds(report: &DeadlineClockReport) -> Vec<DeadlineClockItemKind> {
    report.items.iter().map(|item| item.kind).collect()
}

fn obligation_kinds(report: &ObligationReport) -> Vec<(String, ObligationItemKind)> {
    report
        .items
        .iter()
        .map(|item| (item.thread.clone(), item.kind))
        .collect()
}

// --- §3.3 completion trigger matrix (design §5 test 1) ----------------------

#[test]
fn completion_fires_when_all_conditions_satisfied_and_clock_full() {
    let k = keys(&[("pass_a", 1), ("pass_a", 2)]);
    let t = state(
        thread(
            "thread.quest.run",
            vec![chronicle("pass_a", 1), chronicle("pass_a", 2)],
            3,
            None,
        ),
        3,
        None,
        None,
    );
    let threads = [t];
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(1, 5, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert_eq!(
        deadline_kinds(&report),
        vec![DeadlineClockItemKind::Completion]
    );
    let item = &report.items[0];
    assert_eq!(item.thread, "thread.quest.run");
    assert_eq!((item.filled, item.size), (3, 3));
    assert_eq!(
        item.evidence,
        vec!["chronicle:pass_a#1", "chronicle:pass_a#2"]
    );
    assert!(!item.protected_deadline);
    assert_eq!(item.deadline_status, None);
    assert_eq!(item.deadline_day, None);
}
#[test]
fn partial_clock_blocks_completion() {
    // filled 2 < size 3 ⇒ no completion item (the clock is not full).
    let k = keys(&[("pass_a", 1)]);
    let t = state(
        thread("thread.quest.run", vec![chronicle("pass_a", 1)], 3, None),
        2,
        None,
        None,
    );
    let threads = [t];
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(1, 5, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert!(report.items.is_empty());
}

#[test]
fn zero_clock_completes_on_objective_alone() {
    // clock_size == 0 ⇒ no clock component (size 0, filled 0); the
    // satisfied objective alone fires the completion.
    let k = keys(&[("pass_a", 1)]);
    let done = state(
        thread("thread.quest.done", vec![chronicle("pass_a", 1)], 0, None),
        0,
        None,
        None,
    );
    // Same zero clock but an UNSATISFIED objective ⇒ nothing fires.
    let stalled = state(
        thread(
            "thread.quest.stalled",
            vec![chronicle("pass_missing", 1)],
            0,
            None,
        ),
        0,
        None,
        None,
    );
    let threads = [done, stalled];
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(1, 5, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert_eq!(
        deadline_kinds(&report),
        vec![DeadlineClockItemKind::Completion]
    );
    assert_eq!(report.items[0].thread, "thread.quest.done");
}

#[test]
fn missing_chronicle_key_blocks_completion() {
    // A referenced chronicle key that is NOT in chronicle_keys refuses
    // the completion (liveness gate, §5.2:863-866).
    let k = keys(&[("pass_a", 1)]);
    let t = state(
        thread(
            "thread.quest.run",
            vec![chronicle("pass_a", 1), chronicle("pass_b", 9)],
            1,
            None,
        ),
        1,
        None,
        None,
    );
    let threads = [t];
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(1, 5, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert!(report.items.is_empty());
}

// --- §3.3 Pred blocking (OQ-1) ------------------------------------------------

#[test]
fn pred_condition_blocks_completion_with_named_note() {
    // Even with every chronicle condition satisfied AND the clock full,
    // a Pred condition blocks auto-completion in T6 and emits the named
    // note item instead (conservative: no silent false completions).
    let k = keys(&[("pass_a", 1)]);
    let t = state(
        thread(
            "thread.quest.run",
            vec![chronicle("pass_a", 1), pred("pred.check.anything")],
            2,
            None,
        ),
        2,
        None,
        None,
    );
    let threads = [t];
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(1, 5, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert_eq!(
        deadline_kinds(&report),
        vec![DeadlineClockItemKind::CompletionBlockedUnverifiable]
    );
    assert_eq!(report.items[0].evidence, vec!["pred:pred.check.anything"]);
}

// --- §3.3 overdue boundary (deadline day itself = OnTrack) --------------------

#[test]
fn overdue_item_fires_only_on_overdue_status() {
    // The planner honors the precomputed status: OnTrack (the status the
    // DAL returns ON the deadline day itself) emits nothing; only
    // Overdue (strictly past the effective day) emits.
    let on_track = state(
        thread(
            "thread.quest.ontrack",
            vec![chronicle("pass_x", 1)],
            1,
            None,
        ),
        1,
        Some(DeadlineStatus::OnTrack),
        Some(5),
    );
    let overdue = state(
        thread(
            "thread.quest.overdue",
            vec![chronicle("pass_x", 1)],
            1,
            None,
        ),
        1,
        Some(DeadlineStatus::Overdue),
        Some(5),
    );
    let no_deadline = state(
        thread("thread.quest.none", vec![chronicle("pass_x", 1)], 1, None),
        1,
        None,
        None,
    );
    let k = keys(&[]);
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads = [on_track, overdue, no_deadline];
    let inp = input(1, 6, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    assert_eq!(
        deadline_kinds(&report),
        vec![DeadlineClockItemKind::Overdue]
    );
    let item = &report.items[0];
    assert_eq!(item.thread, "thread.quest.overdue");
    assert!(!item.protected_deadline);
}

// --- OQ-3 failure proposal trigger ---------------------------------------------

#[test]
fn failure_proposal_iff_overdue_and_zero_progress() {
    // Overdue ∧ filled == 0 ⇒ failure_proposal; Overdue ∧ filled > 0 ⇒
    // NO proposal (only the overdue flag). Neither fires OnTrack.
    let stalled = state(
        thread(
            "thread.quest.stalled",
            vec![chronicle("pass_x", 1)],
            2,
            None,
        ),
        0,
        Some(DeadlineStatus::Overdue),
        Some(2),
    );
    let progressed = state(
        thread(
            "thread.quest.progressed",
            vec![chronicle("pass_x", 1)],
            2,
            None,
        ),
        1,
        Some(DeadlineStatus::Overdue),
        Some(2),
    );
    let k = keys(&[]);
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads = [stalled, progressed];
    let inp = input(1, 3, &threads, &k, &no_agreed);
    let report = plan_deadlines_clocks(&inp);
    // Sorted by thread id: progressed ('p') before stalled ('s'); within
    // stalled the kind order is Overdue then FailureProposal.
    assert_eq!(
        deadline_kinds(&report),
        vec![
            DeadlineClockItemKind::Overdue,
            DeadlineClockItemKind::Overdue,
            DeadlineClockItemKind::FailureProposal,
        ]
    );
    assert_eq!(report.items[0].thread, "thread.quest.progressed");
    assert_eq!(report.items[2].kind, DeadlineClockItemKind::FailureProposal);
    assert_eq!(report.items[2].thread, "thread.quest.stalled");
}

// --- §3.6 due-flag window boundary ----------------------------------------------

#[test]
fn due_flag_window_boundary() {
    // Window [10, 20]: `day_before < effective_day <= day_after` — the
    // window start is EXCLUDED, the window end is INCLUDED.
    let mk = |day: i64, raw: &str| {
        state(
            thread(raw, vec![chronicle("pass_missing", 1)], 0, None),
            0,
            None,
            Some(day),
        )
    };
    let threads = vec![
        mk(9, "thread.obligation.a-before"),
        mk(10, "thread.obligation.b-edge-before"),
        mk(11, "thread.obligation.c-inside"),
        mk(20, "thread.obligation.d-edge-after"),
        mk(21, "thread.obligation.e-after"),
    ];
    let k = keys(&[]);
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let inp = input(10, 20, &threads, &k, &no_agreed);
    let report = plan_obligations(&inp);
    let due: Vec<&str> = report
        .items
        .iter()
        .filter(|item| item.kind == ObligationItemKind::Due)
        .map(|item| item.thread.as_str())
        .collect();
    assert_eq!(
        due,
        vec![
            "thread.obligation.c-inside",
            "thread.obligation.d-edge-after"
        ]
    );
}

// --- §3.3 protected-deadline marker (AC4 hook) ---------------------------------

#[test]
fn protected_deadline_marker_flags_items() {
    let agreed: BTreeSet<EntityId> = [ent("event.plan.summit")].into_iter().collect();
    // Player-agreed EVENT deadline + Overdue ⇒ marker true.
    let protected = state(
        thread(
            "thread.quest.protected",
            vec![chronicle("pass_x", 1)],
            1,
            Some(ThreadDeadline::Event(ent("event.plan.summit"))),
        ),
        1,
        Some(DeadlineStatus::Overdue),
        Some(3),
    );
    // Same shape, NON-agreed event ⇒ marker false.
    let unprotected = state(
        thread(
            "thread.quest.unprotected",
            vec![chronicle("pass_x", 1)],
            1,
            Some(ThreadDeadline::Event(ent("event.plan.other"))),
        ),
        1,
        Some(DeadlineStatus::Overdue),
        Some(3),
    );
    // SCHEDULED deadline (no event link) ⇒ marker false even when overdue.
    let scheduled = state(
        thread(
            "thread.quest.scheduled",
            vec![chronicle("pass_x", 1)],
            1,
            Some(ThreadDeadline::Scheduled {
                day: Date::try_from_day_number(3).expect("valid day"),
                window_start: None,
                window_end: None,
            }),
        ),
        1,
        Some(DeadlineStatus::Overdue),
        Some(3),
    );
    let k = keys(&[]);
    let threads = [protected, unprotected, scheduled];
    let inp = input(1, 4, &threads, &k, &agreed);
    let report = plan_deadlines_clocks(&inp);
    // filled > 0 everywhere ⇒ no failure proposals; one Overdue item each.
    let marker = |raw: &str| {
        report
            .items
            .iter()
            .find(|item| item.thread == raw)
            .expect("overdue item emitted")
            .protected_deadline
    };
    assert!(marker("thread.quest.protected"));
    assert!(!marker("thread.quest.unprotected"));
    assert!(!marker("thread.quest.scheduled"));
}

// --- §3.1 input-order independence ----------------------------------------------

#[test]
fn reports_are_input_order_independent() {
    let k = keys(&[("pass_a", 1)]);
    let alpha = state(
        thread("thread.quest.alpha", vec![chronicle("pass_a", 1)], 1, None),
        1,
        None,
        None,
    );
    let beta = state(
        thread(
            "thread.obligation.beta",
            vec![chronicle("pass_a", 1), pred("pred.x.y")],
            1,
            None,
        ),
        0,
        Some(DeadlineStatus::Overdue),
        Some(2),
    );
    let gamma = state(
        thread(
            "thread.quest.gamma",
            vec![chronicle("pass_missing", 1)],
            0,
            None,
        ),
        0,
        None,
        None,
    );
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let forward_threads = [alpha.clone(), beta.clone(), gamma.clone()];
    let reversed_threads = [gamma, beta, alpha];
    let forward = input(1, 3, &forward_threads, &k, &no_agreed);
    let reversed = input(1, 3, &reversed_threads, &k, &no_agreed);
    assert_eq!(
        plan_deadlines_clocks(&forward),
        plan_deadlines_clocks(&reversed)
    );
    assert_eq!(plan_obligations(&forward), plan_obligations(&reversed));
}

// --- §3.2 shared-contract fields ride the shape without T6 reads ----------------

#[test]
fn window_increments_and_event_ids_do_not_change_reports() {
    // T6 checks consume the FULL-LOG derived projection (ClockView) +
    // chronicle_keys — window rows/event ids ride the shared §3.2 input
    // shape (tick/batch build identical inputs) without changing reports.
    let k = keys(&[("pass_a", 1)]);
    let t = state(
        thread("thread.quest.run", vec![chronicle("pass_a", 1)], 1, None),
        1,
        None,
        None,
    );
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads = [t];
    let plain = input(1, 5, &threads, &k, &no_agreed);
    let increments = [WindowIncrement {
        thread: ent("thread.quest.run"),
        net_segments: 1,
        record_ids: vec!["pass_a#1".to_string()],
    }];
    let events = [ent("event.plan.summit")];
    let with_window = BookkeepingInput {
        window_increments: &increments,
        event_ids: &events,
        ..plain
    };
    assert_eq!(
        plan_deadlines_clocks(&plain),
        plan_deadlines_clocks(&with_window)
    );
    assert_eq!(plan_obligations(&plain), plan_obligations(&with_window));
}

// --- empty window invariant --------------------------------------------------------

#[test]
fn empty_window_yields_empty_reports() {
    let k = keys(&[]);
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads: [ThreadState; 0] = [];
    let inp = input(1, 2, &threads, &k, &no_agreed);
    assert!(plan_deadlines_clocks(&inp).items.is_empty());
    assert!(plan_obligations(&inp).items.is_empty());
}

// --- §3.6 obligations stage semantics -----------------------------------------------

#[test]
fn obligations_stage_emits_due_fulfillment_and_unmet_items() {
    let k = keys(&[("pass_a", 1)]);
    // Fulfilled obligation: all conditions satisfied + clock full + due
    // inside the window ⇒ Due + FulfillmentProposal (citing conditions).
    let fulfilled = state(
        thread(
            "thread.obligation.fulfilled",
            vec![chronicle("pass_a", 1)],
            2,
            None,
        ),
        2,
        None,
        Some(15),
    );
    // Unmet obligation: Overdue + objective unsatisfied ⇒ Due (15 ∈
    // window) + Overdue + Unmet.
    let unmet = state(
        thread(
            "thread.obligation.unmet",
            vec![chronicle("pass_missing", 1)],
            2,
            None,
        ),
        0,
        Some(DeadlineStatus::Overdue),
        Some(12),
    );
    // Non-obligation thread with the SAME triggers ⇒ excluded from the
    // obligations stage (subset view, §3.6).
    let quest = state(
        thread("thread.quest.side", vec![chronicle("pass_a", 1)], 2, None),
        2,
        None,
        Some(15),
    );
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads = [fulfilled, unmet, quest];
    let inp = input(10, 20, &threads, &k, &no_agreed);
    let report = plan_obligations(&inp);
    assert_eq!(
        obligation_kinds(&report),
        vec![
            (
                "thread.obligation.fulfilled".to_string(),
                ObligationItemKind::Due
            ),
            (
                "thread.obligation.fulfilled".to_string(),
                ObligationItemKind::FulfillmentProposal
            ),
            (
                "thread.obligation.unmet".to_string(),
                ObligationItemKind::Due
            ),
            (
                "thread.obligation.unmet".to_string(),
                ObligationItemKind::Overdue
            ),
            (
                "thread.obligation.unmet".to_string(),
                ObligationItemKind::Unmet
            ),
        ]
    );
    let fulfillment = report
        .items
        .iter()
        .find(|item| item.kind == ObligationItemKind::FulfillmentProposal)
        .expect("fulfillment proposal emitted");
    assert_eq!(fulfillment.evidence, vec!["chronicle:pass_a#1"]);
}

#[test]
fn obligations_surface_blocked_pred_notes() {
    // Pred conditions block auto-completion (§3.3) — surfaced in the
    // commitment vocabulary too (feeds T8/T9, §3.6).
    let blocked = state(
        thread(
            "thread.obligation.blocked",
            vec![pred("pred.check.x")],
            1,
            None,
        ),
        1,
        None,
        None,
    );
    let k = keys(&[]);
    let no_agreed: BTreeSet<EntityId> = BTreeSet::new();
    let threads = [blocked];
    let inp = input(1, 2, &threads, &k, &no_agreed);
    let report = plan_obligations(&inp);
    assert_eq!(
        obligation_kinds(&report),
        vec![(
            "thread.obligation.blocked".to_string(),
            ObligationItemKind::CompletionBlockedUnverifiable
        )]
    );
    assert_eq!(report.items[0].evidence, vec!["pred:pred.check.x"]);
}

// --- §3.4 obligation kind predicate --------------------------------------------------

#[test]
fn obligation_kind_predicate() {
    assert!(is_obligation_thread(&ent("thread.obligation.smuggle")));
    assert!(!is_obligation_thread(&ent("thread.quest.smuggler-run")));
    // Domain must be `thread` — the kind alone is not enough.
    assert!(!is_obligation_thread(&ent("event.obligation.smuggle")));
}
