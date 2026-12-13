//! T3 integration suite (§3.3 scope hierarchy): kind declaration +
//! instantiation + indexed descendant queries, the five named validation
//! rejections, sibling/cousin exclusion, and label/ref round-trips.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use serious_tavern::store::{ScopeError, Store, StoreError, StoreWrite, WriteOp};

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-scope-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Unwrap helper: declaration must succeed.
fn declare_kind(store: &Store, kind: &str, parent: Option<&str>, label: &str) {
    store
        .declare_scope_kind(kind, parent, label)
        .unwrap_or_else(|e| panic!("declare kind `{kind}`: {e}"));
}

/// Unwrap helper: declaration must succeed.
fn declare_instance(store: &Store, id: &str, kind: &str, parent: Option<&str>, label: &str) {
    store
        .declare_scope_instance(id, kind, parent, label)
        .unwrap_or_else(|e| panic!("declare instance `{id}`: {e}"));
}

/// Build the canonical T3 fixture: region → province → settlement kinds,
/// plus a small instance forest rooted at `scope.region.theland`.
fn fixture(store: &Store) {
    declare_kind(store, "region", None, "Continents and large lands");
    declare_kind(store, "province", Some("region"), "Sub-regions of a region");
    declare_kind(
        store,
        "settlement",
        Some("province"),
        "Towns within a province",
    );
    declare_instance(store, "scope.region.theland", "region", None, "The Land");
    declare_instance(
        store,
        "scope.province.northreach",
        "province",
        Some("scope.region.theland"),
        "Northreach",
    );
    declare_instance(
        store,
        "scope.province.southreach",
        "province",
        Some("scope.region.theland"),
        "Southreach",
    );
    declare_instance(
        store,
        "scope.settlement.windhome",
        "settlement",
        Some("scope.province.northreach"),
        "Windhome",
    );
}

#[test]
fn kind_hierarchy_declare_instantiate_and_descendant_query() {
    let tmp = TempStore::new("hierarchy");
    let store = tmp.create();
    fixture(&store);

    // Kind records round-trip (parent refs + labels).
    let region = store
        .get_scope_kind("region")
        .expect("get kind")
        .expect("region declared");
    assert_eq!(region.parent_kind, None);
    assert_eq!(region.label, "Continents and large lands");
    let province = store
        .get_scope_kind("province")
        .expect("get kind")
        .expect("province declared");
    assert_eq!(province.parent_kind.as_deref(), Some("region"));

    // "Everything in scope X" = X + all descendants, deterministic order.
    let everything = store
        .list_scope_and_descendants("scope.region.theland")
        .expect("descendants");
    let ids: Vec<&str> = everything.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "scope.province.northreach",
            "scope.province.southreach",
            "scope.region.theland",
            "scope.settlement.windhome",
        ]
    );
    // Deterministic = sorted by instance id.
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);

    // Direct children via the indexed child query.
    let children = store
        .list_scope_children("scope.region.theland")
        .expect("children");
    let child_ids: Vec<&str> = children.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        child_ids,
        vec!["scope.province.northreach", "scope.province.southreach"]
    );

    // Unknown root tolerates absence: empty list, not an error.
    let ghost = store
        .list_scope_and_descendants("scope.region.ghost")
        .expect("ghost root");
    assert!(ghost.is_empty());
}

// --- validation rejections (named structured errors, deterministic Display) ---

#[test]
fn rejects_unknown_parent_kind() {
    let tmp = TempStore::new("unknown-parent-kind");
    let store = tmp.create();
    let err = store
        .declare_scope_kind("province", Some("nope"), "x")
        .expect_err("must reject");
    match &err {
        StoreError::Scope(ScopeError::UnknownParentKind { kind, parent_kind }) => {
            assert_eq!(kind.as_str(), "province");
            assert_eq!(parent_kind.as_str(), "nope");
            assert_eq!(
                err.to_string(),
                "scope error: scope kind `province`: unknown parent kind `nope`"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn rejects_parent_kind_cycle() {
    let tmp = TempStore::new("kind-cycle");
    let store = tmp.create();
    // Insert-only declarations make longer cycles unreachable, so the
    // degenerate self-parent case is the cycle surface (§3.3 (b)).
    let err = store
        .declare_scope_kind("loop", Some("loop"), "x")
        .expect_err("self-parent must be rejected as a cycle");
    match &err {
        StoreError::Scope(ScopeError::KindCycle { kind, parent_kind }) => {
            assert_eq!(kind.as_str(), "loop");
            assert_eq!(parent_kind.as_str(), "loop");
            assert_eq!(
                err.to_string(),
                "scope error: scope kind `loop`: parent kind `loop` closes a cycle"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn rejects_unknown_parent_instance() {
    let tmp = TempStore::new("unknown-parent-instance");
    let store = tmp.create();
    declare_kind(&store, "region", None, "r");
    let err = store
        .declare_scope_instance(
            "scope.region.orphan",
            "region",
            Some("scope.region.ghost"),
            "x",
        )
        .expect_err("must reject");
    match &err {
        StoreError::Scope(ScopeError::UnknownParentInstance {
            instance_id,
            parent_instance,
        }) => {
            assert_eq!(instance_id.as_str(), "scope.region.orphan");
            assert_eq!(parent_instance.as_str(), "scope.region.ghost");
            assert_eq!(
                err.to_string(),
                "scope error: scope instance `scope.region.orphan`: \
                 unknown parent instance `scope.region.ghost`"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn rejects_undeclared_instance_kind() {
    let tmp = TempStore::new("undeclared-kind");
    let store = tmp.create();
    let err = store
        .declare_scope_instance("scope.region.theland", "ghost", None, "x")
        .expect_err("must reject");
    match &err {
        StoreError::Scope(ScopeError::UndeclaredKind { instance_id, kind }) => {
            assert_eq!(instance_id.as_str(), "scope.region.theland");
            assert_eq!(kind.as_str(), "ghost");
            assert_eq!(
                err.to_string(),
                "scope error: scope instance `scope.region.theland`: \
                 kind `ghost` is not declared"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn rejects_malformed_ids() {
    let tmp = TempStore::new("malformed");
    let store = tmp.create();
    declare_kind(&store, "region", None, "r");

    // Grammar violation (§1.2): wrong segment count.
    let err = store
        .declare_scope_instance("scope.region", "region", None, "x")
        .expect_err("two segments must be rejected");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::Malformed(_))),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .starts_with("scope error: malformed scope id:"),
        "{err}"
    );

    // Grammar violation: uppercase kind segment fails the word-segment rule.
    let err = store
        .declare_scope_instance("scope.Region.theland", "region", None, "x")
        .expect_err("uppercase kind segment must be rejected");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::Malformed(_))),
        "{err:?}"
    );

    // Parses but unregistered domain → named domain refusal (not Malformed).
    let err = store
        .declare_scope_instance("zzz.hero.aldric", "region", None, "x")
        .expect_err("non-scope domain must be rejected");
    match &err {
        StoreError::Scope(ScopeError::BadDomain { raw, domain }) => {
            assert_eq!(raw.as_str(), "zzz.hero.aldric");
            assert_eq!(domain.as_str(), "zzz");
            assert_eq!(
                err.to_string(),
                "scope error: scope id `zzz.hero.aldric`: domain `zzz` is not `scope`"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Parses AND the domain is registered, but it is not `scope` → named
    // domain refusal (not Malformed, not silently accepted). Regression
    // for the registration-membership hole (review MAJOR-1).
    let err = store
        .declare_scope_instance("char.hero.alice", "region", None, "x")
        .expect_err("registered non-scope domain must be rejected");
    match &err {
        StoreError::Scope(ScopeError::BadDomain { raw, domain }) => {
            assert_eq!(raw.as_str(), "char.hero.alice");
            assert_eq!(domain.as_str(), "char");
            assert_eq!(
                err.to_string(),
                "scope error: scope id `char.hero.alice`: domain `char` is not `scope`"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

// Query-side None/empty paths (review NIT-4): strict grammar on queries,
// tolerant existence — malformed ids are named refusals, absent ones empty.
#[test]
fn query_side_none_and_empty_paths() {
    let tmp = TempStore::new("query-gaps");
    let store = tmp.create();

    // get_scope_kind on an undeclared kind → Ok(None) (no error).
    assert!(store.get_scope_kind("nosuchkind").unwrap().is_none());

    // list_scope_children on a well-formed but unknown parent → empty.
    declare_kind(&store, "region", None, "r");
    let children = store.list_scope_children("scope.region.nowhere").unwrap();
    assert!(children.is_empty());

    // list_scope_children on a malformed parent → named Malformed refusal.
    let err = store
        .list_scope_children("scope.region")
        .expect_err("malformed parent");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::Malformed(_))),
        "{err:?}"
    );

    // list_scope_and_descendants on a malformed scope → same named refusal
    // (query-side grammar matrix: get_scope_instance / list_scope_children /
    // list_scope_and_descendants all refuse malformed ids, tolerate absence).
    let err = store
        .list_scope_and_descendants("scope.region")
        .expect_err("malformed scope");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::Malformed(_))),
        "{err:?}"
    );
}

// --- query semantics ----------------------------------------------------------

#[test]
fn scope_query_excludes_siblings_and_cousins() {
    let tmp = TempStore::new("exclusion");
    let store = tmp.create();
    fixture(&store);
    // Cousin below southreach: seaside is a cousin of windhome.
    declare_instance(
        &store,
        "scope.settlement.seaside",
        "settlement",
        Some("scope.province.southreach"),
        "Seaside",
    );

    // From northreach: self + own descendants only — southreach (sibling)
    // and seaside (cousin) are excluded.
    let north = store
        .list_scope_and_descendants("scope.province.northreach")
        .expect("north scope");
    let ids: Vec<&str> = north.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["scope.province.northreach", "scope.settlement.windhome"]
    );
    assert!(!ids.contains(&"scope.province.southreach"));
    assert!(!ids.contains(&"scope.settlement.seaside"));

    // From the root: the whole forest below it, including the cousin.
    let root = store
        .list_scope_and_descendants("scope.region.theland")
        .expect("root scope");
    let root_ids: Vec<&str> = root.iter().map(|i| i.id.as_str()).collect();
    assert!(root_ids.contains(&"scope.settlement.seaside"));
    assert_eq!(root_ids.len(), 5);
}

#[test]
fn label_and_ref_round_trip() {
    let tmp = TempStore::new("roundtrip");
    let store = tmp.create();
    fixture(&store);

    // Labels survive the write/read boundary verbatim (incl. spaces/punct).
    let windhome = store
        .get_scope_instance("scope.settlement.windhome")
        .expect("get")
        .expect("declared");
    assert_eq!(windhome.label, "Windhome");
    assert_eq!(windhome.kind, "settlement");
    assert_eq!(
        windhome.parent,
        Some(serious_tavern::ids::EntityId::parse("scope.province.northreach").unwrap())
    );

    // Root instances carry a NULL parent ref.
    let root = store
        .get_scope_instance("scope.region.theland")
        .expect("get")
        .expect("declared");
    assert_eq!(root.parent, None);

    // Absent instance → Ok(None); malformed id → named refusal.
    assert!(
        store
            .get_scope_instance("scope.region.ghost")
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.get_scope_instance("not-an-id"),
        Err(StoreError::Scope(ScopeError::Malformed(_)))
    ));
}

#[test]
fn list_by_kind_is_indexed_and_deterministic() {
    let tmp = TempStore::new("by-kind");
    let store = tmp.create();
    fixture(&store);
    declare_instance(
        &store,
        "scope.settlement.riverwood",
        "settlement",
        Some("scope.province.northreach"),
        "Riverwood",
    );

    let settlements = store.list_scope_by_kind("settlement").expect("by kind");
    let ids: Vec<&str> = settlements.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["scope.settlement.riverwood", "scope.settlement.windhome"]
    );
    assert!(store.list_scope_by_kind("ghost").expect("none").is_empty());
}

#[test]
fn duplicate_declarations_are_refused() {
    let tmp = TempStore::new("duplicates");
    let store = tmp.create();
    fixture(&store);

    let err = store
        .declare_scope_kind("region", None, "again")
        .expect_err("dup kind");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::DuplicateKind { .. })),
        "{err:?}"
    );
    let err = store
        .declare_scope_instance("scope.region.theland", "region", None, "again")
        .expect_err("dup instance");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::DuplicateInstance { .. })),
        "{err:?}"
    );
}

#[test]
fn scope_tables_converge_on_reopen() {
    // ensure_scope_tables is idempotent (OQ-2 ruling B): data written in
    // one session survives reopen with no migration step.
    let tmp = TempStore::new("reopen");
    {
        let store = tmp.create();
        fixture(&store);
    }
    let store = Store::open(tmp.path()).expect("reopen");
    let root = store
        .get_scope_instance("scope.region.theland")
        .expect("query after reopen")
        .expect("still declared");
    assert_eq!(root.label, "The Land");
}

// --- QA-round additions (task 0006-T3) ---------------------------------------

// NIT-1 regression (review round 1): the duplicate check runs FIRST in
// declare_scope_kind, so re-declaring an existing kind ALWAYS reports
// DuplicateKind — never a parent-ref error, whatever the parent arg is.
#[test]
fn redeclaring_existing_kind_reports_duplicate_before_parent_errors() {
    let tmp = TempStore::new("dup-first");
    let store = tmp.create();
    declare_kind(&store, "region", None, "r");

    // Unknown parent: on a fresh kind this would be UnknownParentKind.
    let err = store
        .declare_scope_kind("region", Some("nope"), "again")
        .expect_err("dup must win over unknown parent");
    match &err {
        StoreError::Scope(ScopeError::DuplicateKind { kind }) => {
            assert_eq!(kind.as_str(), "region");
            assert_eq!(
                err.to_string(),
                "scope error: scope kind `region` already declared"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Degenerate self-parent: on a fresh kind this would be KindCycle.
    let err = store
        .declare_scope_kind("region", Some("region"), "again")
        .expect_err("dup must win over self-parent cycle");
    assert!(
        matches!(err, StoreError::Scope(ScopeError::DuplicateKind { .. })),
        "{err:?}"
    );
}

// §3.3: kind names validate against the §1.2 word-segment grammar
// (`^[a-z][a-z0-9_]*$`) — the kind-side counterpart of the instance-id
// grammar coverage in rejects_malformed_ids (previously untested path).
#[test]
fn rejects_bad_kind_names() {
    let tmp = TempStore::new("bad-kind-name");
    let store = tmp.create();

    // Uppercase kind name fails the grammar.
    let err = store
        .declare_scope_kind("Region", None, "x")
        .expect_err("uppercase kind name must be rejected");
    match &err {
        StoreError::Scope(ScopeError::BadKindName { raw }) => {
            assert_eq!(raw.as_str(), "Region");
            assert_eq!(
                err.to_string(),
                "scope error: invalid scope kind name `Region`: \
                 expected `^[a-z][a-z0-9_]*$`"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Parent-name grammar is checked BEFORE parent existence: a well-formed
    // new kind with a malformed parent reports BadKindName, not
    // UnknownParentKind.
    let err = store
        .declare_scope_kind("child", Some("Bad"), "x")
        .expect_err("malformed parent name must be rejected");
    match &err {
        StoreError::Scope(ScopeError::BadKindName { raw }) => {
            assert_eq!(raw.as_str(), "Bad");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Refused declarations leave nothing behind.
    assert!(store.get_scope_kind("Region").unwrap().is_none());
    assert!(store.get_scope_kind("child").unwrap().is_none());

    // Positive control: underscore is legal in word segments (unlike slugs).
    declare_kind(&store, "dark_magic", None, "ok");
    assert!(store.get_scope_kind("dark_magic").unwrap().is_some());
}

// Multi-root forest: "everything in scope X" is per-root — the BFS from one
// root must never cross into another root's tree (no prior test had two
// roots; the fixture is a single tree).
#[test]
fn descendant_query_is_isolated_per_root() {
    let tmp = TempStore::new("forest");
    let store = tmp.create();
    declare_kind(&store, "region", None, "r");
    declare_kind(&store, "settlement", Some("region"), "s");
    // Two independent roots, each with one child.
    declare_instance(&store, "scope.region.alpha", "region", None, "Alpha");
    declare_instance(
        &store,
        "scope.settlement.alphahome",
        "settlement",
        Some("scope.region.alpha"),
        "Alpha home",
    );
    declare_instance(&store, "scope.region.beta", "region", None, "Beta");
    declare_instance(
        &store,
        "scope.settlement.betahome",
        "settlement",
        Some("scope.region.beta"),
        "Beta home",
    );

    let alpha = store
        .list_scope_and_descendants("scope.region.alpha")
        .expect("alpha scope");
    let alpha_ids: Vec<&str> = alpha.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        alpha_ids,
        vec!["scope.region.alpha", "scope.settlement.alphahome"]
    );

    let beta = store
        .list_scope_and_descendants("scope.region.beta")
        .expect("beta scope");
    let beta_ids: Vec<&str> = beta.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        beta_ids,
        vec!["scope.region.beta", "scope.settlement.betahome"]
    );

    // Neither root sees the other's tree.
    assert!(!alpha_ids.contains(&"scope.region.beta"));
    assert!(!alpha_ids.contains(&"scope.settlement.betahome"));
    assert!(!beta_ids.contains(&"scope.region.alpha"));
    assert!(!beta_ids.contains(&"scope.settlement.alphahome"));

    // Child listing stays per-parent too.
    let children = store
        .list_scope_children("scope.region.alpha")
        .expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id.as_str(), "scope.settlement.alphahome");
}

// Corrupt-data defence (module rustdoc: the visited sets are "defence
// against corrupt data"). Insert-only declarations make cycles unreachable
// through the guarded API, so the cyclic rows are injected raw via
// apply_write — the same bypass precedent as the chronicle MINOR-1
// regression test. Proves: a non-self KIND cycle is rejected by the
// ancestor walk, and a cyclic instance graph does not hang the BFS and
// yields every node exactly once.
#[test]
fn corrupt_cycle_data_is_rejected_and_traversal_terminates() {
    let tmp = TempStore::new("corrupt-cycle");
    let store = tmp.create();

    // --- kind side: a pre-existing two-kind cycle (a → b → a) must be
    // caught by the ancestor walk, not loop forever.
    for (kind, parent) in [("a", "b"), ("b", "a")] {
        store
            .apply_write(&StoreWrite {
                table: "scope_kinds".to_string(),
                op: WriteOp::Insert,
                row: json!({
                    "kind": kind,
                    "parent_kind": parent,
                    "label": "corrupt",
                }),
            })
            .expect("raw kind insert");
    }
    let err = store
        .declare_scope_kind("c", Some("a"), "x")
        .expect_err("cycle must be rejected");
    match &err {
        StoreError::Scope(ScopeError::KindCycle { kind, parent_kind }) => {
            assert_eq!(kind.as_str(), "c");
            assert_eq!(parent_kind.as_str(), "a");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    // The walk terminated without inserting the refused kind.
    assert!(store.get_scope_kind("c").unwrap().is_none());

    // --- instance side: a cyclic parent ref (x ↔ y) must not hang the
    // BFS, and every node appears exactly once (visited-set defence).
    declare_kind(&store, "region", None, "r");
    for (id, parent) in [
        ("scope.region.x", "scope.region.y"),
        ("scope.region.y", "scope.region.x"),
    ] {
        store
            .apply_write(&StoreWrite {
                table: "scope_instances".to_string(),
                op: WriteOp::Insert,
                row: json!({
                    "instance_id": id,
                    "kind": "region",
                    "parent_instance": parent,
                    "label": "corrupt",
                }),
            })
            .expect("raw instance insert");
    }
    let scope = store
        .list_scope_and_descendants("scope.region.x")
        .expect("traversal must terminate");
    let ids: Vec<&str> = scope.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, vec!["scope.region.x", "scope.region.y"]);
}
