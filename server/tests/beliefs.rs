//! T3 integration suite (§5.3, task 0008): beliefs + insert-only
//! belief evidence — the D1 schema (one anchored subject, frozen
//! stance, scope anchor, visibility tag), D2 write gates (id domain →
//! duplicate → subject/holder/scope liveness), D3 the insert-only
//! evidence history (typed provenance at write; append-only; duplicate
//! citations allowed), D4 the edges seam flip (belief_ref liveness at
//! create; dangling inclusion), D5 the believed-by query views (over
//! belief RECORDS, never the §4.2 JSON pointer), D6 the named error
//! taxonomy, and the two-pass dangling report (retired ≠ missing;
//! chronicle/pred/scope exclusions named; rep refs liveness-gated and
//! report-included since the T4 flip of tension T3-a). Every error path is a
//! NAMED error; corrupt cells refuse LOUDLY on read (raw-seed
//! precedent — never silently default).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::beliefs::{
    BeliefError, BeliefStance, BeliefSubject, append_belief_evidence, beliefs_about_subject,
    beliefs_held_by_holder, create_belief, dangling_report, evidence_for_belief, get_belief,
    list_beliefs, retire_belief, update_belief,
};
use serious_tavern::characters::Provenance as CharProvenance;
use serious_tavern::characters::{create_character, retire_character};
use serious_tavern::chronicle::Provenance;
use serious_tavern::edges::create_edge;
use serious_tavern::ids::{EntityId, RefStatus};
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::reputation::{create_rep, retire_rep};
use serious_tavern::store::Store;
use serious_tavern::tombstone;
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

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
            "st-beliefs-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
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

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid id")
}

/// Seed one live character (holder/endpoint liveness fixture).
fn seed_char(store: &Store, raw: &str, label: &str) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        CharProvenance::Campaign,
        None,
        label,
        &json!({ "basics": { "name": label } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    cid
}

/// Seed one live org (holder liveness fixture — org-level beliefs are
/// first-class, §5.3 L897-899).
fn seed_org(store: &Store, raw: &str, label: &str) -> EntityId {
    let oid = id(raw);
    create_org(
        store,
        &oid,
        "faction",
        OrgProvenance::Campaign,
        None,
        label,
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed org");
    oid
}

/// Build the scope fixture belief scope anchors resolve against.
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Seed one live edge (edge-subject fixture — `edge.*` subjects gate
/// at write, so the edge needs a live row with live char endpoints).
fn seed_edge(store: &Store, edge: &str, from: &EntityId, to: &EntityId) -> EntityId {
    let eid = id(edge);
    create_edge(
        store,
        &eid,
        &format!("label-{edge}"),
        from,
        to,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
    eid
}

/// Raw-SQL `chronicle` row insert (bypasses the append-side gates) —
/// seeds the `(pass_id, step_seq)` pair a belief subject/evidence
/// citation resolves against. The derived row id is
/// `{pass_id}#{step_seq}` (threads `seed_raw_chronicle` verbatim).
fn seed_raw_chronicle(store: &Store, pass_id: &str, step_seq: i64) {
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(format!("{pass_id}#{step_seq}")),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("thread.progress".to_string()),
                Value::Text(json!({}).to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed raw chronicle row");
}

/// Raw-SQL `item_catalog` row insert (items.rs raw-seed precedent) —
/// seeds an `item.*` liveness row without the item write surface.
fn seed_raw_item(store: &Store, catalog_id: &str) {
    store
        .query(
            "INSERT INTO item_catalog \
             (catalog_id, name, description, category, resclass_ref, properties, \
              provenance) \
             VALUES (?, ?, ?, ?, NULL, ?, ?)",
            &[
                Value::Text(catalog_id.to_string()),
                Value::Text("Raw".to_string()),
                Value::Text(String::new()),
                Value::Text(String::new()),
                Value::Text("{}".to_string()),
                Value::Text("campaign".to_string()),
            ],
        )
        .expect("seed raw item row");
}

/// Raw-SQL `beliefs` row insert (bypasses the create gates —
/// seed_raw_arc/seed_raw_edge precedent) so a row can carry corrupt
/// cells (bad stance/visibility/subject JSON) or refs the write gates
/// would refuse. Used ONLY by the corrupt-read refusal fixtures.
fn seed_raw_belief(
    store: &Store,
    belief_id: &str,
    subject: serde_json::Value,
    holder: &str,
    stance: &str,
    visibility: &str,
) {
    store
        .query(
            "INSERT INTO beliefs \
             (belief_id, subject, holder, stance, scope_anchor, visibility) \
             VALUES (?, ?, ?, ?, NULL, ?)",
            &[
                Value::Text(belief_id.to_string()),
                Value::Text(subject.to_string()),
                Value::Text(holder.to_string()),
                Value::Text(stance.to_string()),
                Value::Text(visibility.to_string()),
            ],
        )
        .expect("raw-seed belief row");
}
// --- CRUD (§5.3 record lifecycle) ------------------------------------------------

#[test]
fn crud_roundtrip() {
    let tmp = TempStore::new("crud-roundtrip");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    let created = create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");
    assert_eq!(created.id, id("belief.conviction.trust"));
    assert_eq!(created.subject, BeliefSubject::Char(bob.clone()));
    assert_eq!(created.holder, alice);
    assert_eq!(created.stance, BeliefStance::Held);
    assert_eq!(created.scope_anchor, None);
    assert_eq!(created.visibility, Visibility::Player);
    assert!(created.evidence.is_empty());

    // Every stored field survives the read path (full record, D5).
    let got = get_belief(&store, &id("belief.conviction.trust"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got, created);

    // list_beliefs returns the same full records, deterministic order.
    let listed = list_beliefs(&store, None).expect("list");
    assert_eq!(listed, vec![created]);
}

#[test]
fn crud_duplicate_and_unknown() {
    let tmp = TempStore::new("crud-dup");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Unknown ids read as None (never an error); an untouched store
    // lists empty.
    assert!(list_beliefs(&store, None).expect("empty list").is_empty());
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create first");

    // PK collision is named up front (DuplicateBelief, D6 — not a raw
    // store-level constraint error).
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.conviction.trust"),
            &BeliefSubject::Char(bob.clone()),
            &alice,
            BeliefStance::Uncertain,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::DuplicateBelief { id }) if id == "belief.conviction.trust"
    ));

    // Unknown ids read as None (never an error).
    assert!(
        get_belief(&store, &id("belief.conviction.ghost"), None)
            .expect("get unknown")
            .is_none()
    );

    // Bad id domain refuses BEFORE any other gate (validation order,
    // D6: id domain → duplicate → subject/holder/scope).
    assert!(matches!(
        create_belief(
            &store,
            &id("char.npc.alice"),
            &BeliefSubject::Char(bob),
            &alice,
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::BadBeliefId { raw }) if raw == "char.npc.alice"
    ));
}

#[test]
fn update_patch_semantics() {
    let tmp = TempStore::new("update-patch");
    let store = tmp.create();
    scope_fixture(&store);
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let carol = seed_char(&store, "char.npc.carol", "Carol");

    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Subject patch: full re-gate, then replace.
    let patched = update_belief(
        &store,
        &id("belief.conviction.trust"),
        Some(BeliefSubject::Char(carol.clone())),
        None,
        None,
        None,
    )
    .expect("patch subject");
    assert_eq!(patched.subject, BeliefSubject::Char(carol.clone()));
    assert_eq!(patched.holder, alice);

    // Holder patch.
    let patched = update_belief(
        &store,
        &id("belief.conviction.trust"),
        None,
        Some(&carol),
        None,
        None,
    )
    .expect("patch holder");
    assert_eq!(patched.holder, carol);
    assert_eq!(patched.subject, BeliefSubject::Char(carol));

    // Scope anchor: Some(Some(_)) sets, Some(None) clears (arcs
    // update_arc Option<Option<&EntityId>> encoding).
    let scope = id("scope.region.theland");
    let patched = update_belief(
        &store,
        &id("belief.conviction.trust"),
        None,
        None,
        Some(Some(&scope)),
        None,
    )
    .expect("set scope");
    assert_eq!(patched.scope_anchor, Some(scope.clone()));
    let patched = update_belief(
        &store,
        &id("belief.conviction.trust"),
        None,
        None,
        Some(None),
        None,
    )
    .expect("clear scope");
    assert_eq!(patched.scope_anchor, None);

    // Visibility patch (typed — no parse gate).
    let patched = update_belief(
        &store,
        &id("belief.conviction.trust"),
        None,
        None,
        None,
        Some(Visibility::Gm),
    )
    .expect("patch visibility");
    assert_eq!(patched.visibility, Visibility::Gm);

    // STANCE IS FROZEN (D2/D3): the update surface physically cannot
    // reach the stance column — no parameter exists — so it survives
    // every patch above untouched.
    assert_eq!(patched.stance, BeliefStance::Held);

    // An all-None patch is a no-op returning the unchanged record.
    let unchanged = update_belief(
        &store,
        &id("belief.conviction.trust"),
        None,
        None,
        None,
        None,
    )
    .expect("no-op patch");
    assert_eq!(unchanged, patched);
}

#[test]
fn update_regates_and_unknown() {
    let tmp = TempStore::new("update-regate");
    let store = tmp.create();
    scope_fixture(&store);
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Unknown id refuses (no tombstone minted by a failed update).
    assert!(matches!(
        update_belief(
            &store,
            &id("belief.conviction.ghost"),
            None,
            None,
            None,
            None,
        ),
        Err(BeliefError::UnknownBelief { id }) if id == "belief.conviction.ghost"
    ));

    // Every patched field re-runs its FULL write gate (D6).
    assert!(matches!(
        update_belief(
            &store,
            &id("belief.conviction.trust"),
            Some(BeliefSubject::Char(id("char.npc.ghost"))),
            None,
            None,
            None,
        ),
        Err(BeliefError::UnknownSubject { .. })
    ));
    assert!(matches!(
        update_belief(
            &store,
            &id("belief.conviction.trust"),
            None,
            Some(&id("org.faction.ghost")),
            None,
            None,
        ),
        Err(BeliefError::UnknownHolder { .. })
    ));
    assert!(matches!(
        update_belief(
            &store,
            &id("belief.conviction.trust"),
            None,
            None,
            Some(Some(&id("scope.region.nowhere"))),
            None,
        ),
        Err(BeliefError::UnknownScopeAnchor { .. })
    ));
    assert!(matches!(
        update_belief(
            &store,
            &id("belief.conviction.trust"),
            None,
            None,
            Some(Some(&id("char.npc.alice"))),
            None,
        ),
        Err(BeliefError::BadScopeAnchor { .. })
    ));
}

// --- subjects (D1: one anchored ref, never prose) ---------------------------------

#[test]
fn subject_chronicle_live_and_refused() {
    let tmp = TempStore::new("subject-chronicle");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    seed_raw_chronicle(&store, "pass.one", 7);

    // A chronicle subject is a (pass_id, step_seq) PK pair, gated at
    // write against the chronicle PK — NOT an EntityId (T3-e).
    let subject = BeliefSubject::Chronicle {
        pass_id: "pass.one".to_string(),
        step_seq: 7,
    };
    create_belief(
        &store,
        &id("belief.memory.saw"),
        &subject,
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create chronicle-subject belief");
    let got = get_belief(&store, &id("belief.memory.saw"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.subject, subject);

    // A pair with no chronicle row refuses with the named error.
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.memory.ghost"),
            &BeliefSubject::Chronicle {
                pass_id: "pass.ghost".to_string(),
                step_seq: 9,
            },
            &alice,
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::UnknownChronicleSubject { pass_id, step_seq })
            if pass_id == "pass.ghost" && step_seq == 9
    ));
}

#[test]
fn subject_edge_char_org_item_liveness() {
    let tmp = TempStore::new("subject-liveness");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");
    seed_raw_item(&store, "item.catalog.sword");
    let edge = seed_edge(&store, "rel.edge.alice-bob", &alice, &bob);

    // Live refs of every liveness-gated kind are accepted (D2).
    for (raw, subject) in [
        ("belief.edge.ally", BeliefSubject::Edge(edge.clone())),
        ("belief.char.trust", BeliefSubject::Char(bob.clone())),
        ("belief.org.loyalty", BeliefSubject::Org(guild.clone())),
        (
            "belief.item.sword",
            BeliefSubject::Item(id("item.catalog.sword")),
        ),
    ] {
        create_belief(
            &store,
            &id(raw),
            &subject,
            &alice,
            BeliefStance::Held,
            None,
            Visibility::Player,
        )
        .expect("create live-subject belief");
    }

    // Non-live refs of the SAME kinds refuse with the named error —
    // the truth-vs-belief split (§5.3): the subject is a reference, so
    // a dead reference is a dead belief, refused at write.
    for raw in [
        "belief.edge.ghost",
        "belief.char.ghost",
        "belief.org.ghost",
        "belief.item.ghost",
    ] {
        let subject = match raw {
            "belief.edge.ghost" => BeliefSubject::Edge(id("rel.edge.ghost")),
            "belief.char.ghost" => BeliefSubject::Char(id("char.npc.ghost")),
            "belief.org.ghost" => BeliefSubject::Org(id("org.faction.ghost")),
            _ => BeliefSubject::Item(id("item.catalog.ghost")),
        };
        assert!(
            matches!(
                create_belief(
                    &store,
                    &id(raw),
                    &subject,
                    &alice,
                    BeliefStance::Held,
                    None,
                    Visibility::Player,
                ),
                Err(BeliefError::UnknownSubject { .. })
            ),
            "{raw} must refuse with UnknownSubject"
        );
    }
}

#[test]
fn subject_rep_liveness_gate() {
    let tmp = TempStore::new("subject-rep-liveness");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");

    // T4 flip (tension T3-a): `rep.*` subjects are LIVENESS-GATED vs
    // the `rep` table — unknown vs retired named distinctly (§1.2),
    // mirroring the reputation module's own split. The T3 grammar-only
    // coverage inverts here (not deleted): live creates, dead refuses.
    let rep = id("rep.reputation.alice");
    create_rep(&store, &rep, &alice, &guild, Visibility::Player).expect("create rep");

    // Live rep: creates + reads back verbatim.
    create_belief(
        &store,
        &id("belief.reputation.fear"),
        &BeliefSubject::Rep(rep.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create live-rep-subject belief");
    let got = get_belief(&store, &id("belief.reputation.fear"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.subject, BeliefSubject::Rep(rep.clone()));

    // Retired rep: refuses RetiredRepSubject (tombstone beats absence).
    retire_rep(&store, &rep).expect("retire rep");
    assert!(
        matches!(
            create_belief(
                &store,
                &id("belief.reputation.retired"),
                &BeliefSubject::Rep(rep.clone()),
                &alice,
                BeliefStance::Held,
                None,
                Visibility::Player,
            ),
            Err(BeliefError::RetiredRepSubject { .. })
        ),
        "retired rep must refuse with RetiredRepSubject"
    );

    // Never-created rep: refuses UnknownRepSubject — named distinctly.
    assert!(
        matches!(
            create_belief(
                &store,
                &id("belief.reputation.ghost"),
                &BeliefSubject::Rep(id("rep.reputation.ghost")),
                &alice,
                BeliefStance::Held,
                None,
                Visibility::Player,
            ),
            Err(BeliefError::UnknownRepSubject { .. })
        ),
        "unknown rep must refuse with UnknownRepSubject"
    );
}

#[test]
fn subject_pred_grammar_only() {
    let tmp = TempStore::new("subject-pred");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");

    // T3-f: `pred.*` STAYS GRAMMAR-ONLY until T8/T9 — no predicate
    // table, so a pred subject creates WITHOUT any liveness gate (arcs
    // pred-skip precedent) and carries no EntityId anchor (excluded
    // from the dangling report, named in `dangling_report` docs).
    // T8/T9 FLIP: add the gate + report participation.
    let subject = BeliefSubject::Pred(id("pred.predicate.knows-alice"));
    create_belief(
        &store,
        &id("belief.predicate.knows"),
        &subject,
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create grammar-only-subject belief");
    let got = get_belief(&store, &id("belief.predicate.knows"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.subject, subject);
    assert!(subject.anchored_id().is_none());
}

#[test]
fn subject_bad_json_read_refusal() {
    let tmp = TempStore::new("subject-bad-json");
    let store = tmp.create();

    // Corrupt stored subject cells refuse LOUDLY on read (raw-seed
    // precedent). The write API takes a TYPED subject, so bad shapes
    // are unrepresentable at write — the read side is the only firing
    // site for BadSubject (T2 QA deviation-4 precedent).
    let cases: [(serde_json::Value, &str); 4] = [
        (json!({ "kind": "char" }), "missing id"), // T3 grammar violation
        (json!({ "kind": "ghost", "id": "x" }), "unknown kind"),
        (
            json!({ "kind": "char", "id": "not-an-id" }),
            "bad id grammar",
        ),
        (
            json!("prose"),
            "not an object — prose is never a subject (D1)",
        ),
    ];
    for (i, (subject, why)) in cases.into_iter().enumerate() {
        let raw_id = format!("belief.corrupt.{}", (b'a' + i as u8) as char);
        seed_raw_belief(
            &store,
            &raw_id,
            subject.clone(),
            "char.npc.alice",
            "held",
            "player",
        );
        let expected = subject.to_string();
        assert!(
            matches!(
                get_belief(&store, &id(&raw_id), None),
                Err(BeliefError::BadSubject { raw }) if raw == expected
            ),
            "corrupt subject {subject} ({why}) must refuse with BadSubject naming the raw cell"
        );
        // A corrupt row poisons every list/read path that touches it.
        assert!(matches!(
            list_beliefs(&store, None),
            Err(BeliefError::BadSubject { .. })
        ));
    }
}

#[test]
fn subject_json_roundtrip() {
    // Every kind survives strict-JSON to_json/from_json (D1 storage
    // form), and anchored_id classifies exactly the liveness-gated kinds.
    let bob = id("char.npc.bob");
    let cases = [
        BeliefSubject::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 7,
        },
        BeliefSubject::Edge(id("rel.edge.alice-bob")),
        BeliefSubject::Char(bob.clone()),
        BeliefSubject::Org(id("org.faction.guild")),
        BeliefSubject::Item(id("item.catalog.sword")),
        BeliefSubject::Rep(id("rep.reputation.alice")),
        BeliefSubject::Pred(id("pred.predicate.knows-alice")),
    ];
    for subject in cases {
        let round = BeliefSubject::from_json(&subject.to_json())
            .unwrap_or_else(|e| panic!("roundtrip {:?}: {e}", subject.to_json()));
        assert_eq!(round, subject);
        let anchored = matches!(
            subject,
            BeliefSubject::Edge(_)
                | BeliefSubject::Char(_)
                | BeliefSubject::Org(_)
                | BeliefSubject::Item(_)
                | BeliefSubject::Rep(_)
        );
        assert_eq!(subject.anchored_id().is_some(), anchored);
    }
    // Non-object / unknown-kind JSON refuses (Err, named String).
    assert!(BeliefSubject::from_json(&json!("prose")).is_err());
    assert!(BeliefSubject::from_json(&json!({ "kind": "ghost" })).is_err());
}

// --- holders (D2: single char/org ref, liveness-gated) ----------------------------

#[test]
fn holder_char_org_live() {
    let tmp = TempStore::new("holder-live");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Char-level belief.
    create_belief(
        &store,
        &id("belief.char.trust-bob"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create char-held belief");

    // Org-level belief is FIRST-CLASS (§5.3 L897-899 — institutions
    // hold beliefs, not just characters).
    create_belief(
        &store,
        &id("belief.org.doctrine"),
        &BeliefSubject::Char(bob),
        &guild,
        BeliefStance::Disbelieved,
        None,
        Visibility::Gm,
    )
    .expect("create org-held belief");

    for (raw, holder) in [
        ("belief.char.trust-bob", alice),
        ("belief.org.doctrine", guild),
    ] {
        let got = get_belief(&store, &id(raw), None)
            .expect("get")
            .expect("present");
        assert_eq!(got.holder, holder);
    }
}

#[test]
fn holder_unknown_and_bad_domain() {
    let tmp = TempStore::new("holder-unknown");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Well-formed char/org domain but no live row → UnknownHolder.
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.char.ghost"),
            &BeliefSubject::Char(bob.clone()),
            &id("char.npc.ghost"),
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::UnknownHolder { .. })
    ));
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.org.ghost"),
            &BeliefSubject::Char(bob),
            &id("org.faction.ghost"),
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::UnknownHolder { .. })
    ));

    // Wrong domain entirely (holder must be char/org) → BadHolder.
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.item.misuse"),
            &BeliefSubject::Char(alice.clone()),
            &id("item.catalog.sword"),
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::BadHolder { raw }) if raw == "item.catalog.sword"
    ));
}

// --- stance (D2: FROZEN at creation) ------------------------------------------------

#[test]
fn stance_roundtrip_all_three() {
    let tmp = TempStore::new("stance-roundtrip");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // The closed set (D2): held / disbelieved / uncertain — every
    // member round-trips through storage and the parse surface.
    let stances = [
        ("belief.stance.a", BeliefStance::Held),
        ("belief.stance.b", BeliefStance::Disbelieved),
        ("belief.stance.c", BeliefStance::Uncertain),
    ];
    for (raw, stance) in stances {
        create_belief(
            &store,
            &id(raw),
            &BeliefSubject::Char(bob.clone()),
            &alice,
            stance,
            None,
            Visibility::Player,
        )
        .expect("create");
        assert_eq!(BeliefStance::parse(stance.as_str()), Some(stance));
        let got = get_belief(&store, &id(raw), None)
            .expect("get")
            .expect("present");
        assert_eq!(got.stance, stance);
    }
    // Closed set — anything else refuses.
    assert!(BeliefStance::parse("wobbly").is_none());
    assert!(BeliefStance::parse("HELD").is_none());
}

#[test]
fn stance_frozen_at_creation() {
    let tmp = TempStore::new("stance-frozen");
    let store = tmp.create();
    scope_fixture(&store);
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let carol = seed_char(&store, "char.npc.carol", "Carol");

    create_belief(
        &store,
        &id("belief.stance.frozen"),
        &BeliefSubject::Char(alice.clone()),
        &alice,
        BeliefStance::Uncertain,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Patch EVERY mutable field — stance must survive untouched (D2:
    // frozen; the update surface has no stance parameter at all, and
    // the column is the typed seam for future §9 mutators, D3).
    let patched = update_belief(
        &store,
        &id("belief.stance.frozen"),
        Some(BeliefSubject::Char(carol.clone())),
        Some(&carol),
        Some(Some(&id("scope.region.theland"))),
        Some(Visibility::Gm),
    )
    .expect("patch all");
    assert_eq!(patched.stance, BeliefStance::Uncertain);
    assert_eq!(patched.subject, BeliefSubject::Char(carol.clone()));
    assert_eq!(patched.holder, carol);
    assert_eq!(patched.scope_anchor, Some(id("scope.region.theland")));
    assert_eq!(patched.visibility, Visibility::Gm);
}

#[test]
fn stance_bad_raw_refusal() {
    let tmp = TempStore::new("stance-bad");
    let store = tmp.create();

    // Corrupt stance cell refuses LOUDLY on read (raw-seed precedent —
    // the write API takes a TYPED stance, so bad tokens are
    // unrepresentable at write; the read side is the firing site).
    seed_raw_belief(
        &store,
        "belief.stance.corrupt",
        json!({ "kind": "char", "id": "char.npc.alice" }),
        "char.npc.alice",
        "wobbly",
        "player",
    );
    assert!(matches!(
        get_belief(&store, &id("belief.stance.corrupt"), None),
        Err(BeliefError::BadStance { raw }) if raw == "wobbly"
    ));
    assert!(matches!(
        list_beliefs(&store, None),
        Err(BeliefError::BadStance { .. })
    ));
}

// --- evidence (D3: insert-only history, per-citation provenance) -------------------

#[test]
fn evidence_append_seq_order() {
    let tmp = TempStore::new("evidence-order");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_raw_chronicle(&store, "pass.one", 1);
    seed_raw_chronicle(&store, "pass.one", 2);
    seed_raw_chronicle(&store, "pass.two", 5);

    create_belief(
        &store,
        &id("belief.memory.witness"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Appends mint (belief_id, seq) slots in order; each citation
    // carries its OWN provenance tag (§1.5 — per-row, never shared).
    let l1 = append_belief_evidence(
        &store,
        &id("belief.memory.witness"),
        "pass.one",
        1,
        Provenance::Observed,
    )
    .expect("append 1");
    let l2 = append_belief_evidence(
        &store,
        &id("belief.memory.witness"),
        "pass.one",
        2,
        Provenance::Simulated,
    )
    .expect("append 2");
    let l3 = append_belief_evidence(
        &store,
        &id("belief.memory.witness"),
        "pass.two",
        5,
        Provenance::Authored,
    )
    .expect("append 3");
    assert_eq!((l1.seq, l2.seq, l3.seq), (1, 2, 3));

    // Reads return the history in (seq) order with typed provenance.
    let history = evidence_for_belief(&store, &id("belief.memory.witness")).expect("history");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].seq, 1);
    assert_eq!(history[0].pass_id, "pass.one");
    assert_eq!(history[0].step_seq, 1);
    assert_eq!(history[0].provenance, Provenance::Observed);
    assert_eq!(history[1].provenance, Provenance::Simulated);
    assert_eq!(history[2].provenance, Provenance::Authored);

    // Full records (list/get) embed the same history (D5: T6
    // belief_query consumes them without a second query path).
    let listed = list_beliefs(&store, None).expect("list");
    assert_eq!(listed[0].evidence, history);

    // D3 behavioural proof (brief area 5 item 2): an UPDATE on the
    // belief record (patching a mutable field — visibility here) NEVER
    // touches the evidence history. update_belief takes NO evidence
    // parameter and the table is append-only with exactly one writer,
    // so the history comes back IDENTICAL (seq order, provenance,
    // pass/step) after the update.
    let patched = update_belief(
        &store,
        &id("belief.memory.witness"),
        None,
        None,
        None,
        Some(Visibility::Gm),
    )
    .expect("patch visibility");
    assert_eq!(patched.visibility, Visibility::Gm);
    let after = evidence_for_belief(&store, &id("belief.memory.witness")).expect("history");
    assert_eq!(after, history);
    assert_eq!((after[0].seq, after[1].seq, after[2].seq), (1, 2, 3));
    assert_eq!(
        (
            &after[0].pass_id,
            &after[0].step_seq,
            &after[2].pass_id,
            &after[2].step_seq,
        ),
        (&"pass.one".to_string(), &1, &"pass.two".to_string(), &5)
    );
    assert_eq!(after[0].provenance, Provenance::Observed);
    assert_eq!(after[1].provenance, Provenance::Simulated);
    assert_eq!(after[2].provenance, Provenance::Authored);
}

#[test]
fn evidence_duplicate_citations_allowed() {
    let tmp = TempStore::new("evidence-dup");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_raw_chronicle(&store, "pass.one", 1);

    create_belief(
        &store,
        &id("belief.memory.twice"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // T3-d: duplicate citations are ALLOWED — the same record may be
    // cited twice (e.g. observed AND simulated), each as its own row
    // with its own seq + provenance; the PK is (belief_id, seq), not
    // the citation payload.
    append_belief_evidence(
        &store,
        &id("belief.memory.twice"),
        "pass.one",
        1,
        Provenance::Observed,
    )
    .expect("first citation");
    append_belief_evidence(
        &store,
        &id("belief.memory.twice"),
        "pass.one",
        1,
        Provenance::Simulated,
    )
    .expect("duplicate citation");

    let history = evidence_for_belief(&store, &id("belief.memory.twice")).expect("history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].seq, 1);
    assert_eq!(history[1].seq, 2);
    assert_eq!(history[0].provenance, Provenance::Observed);
    assert_eq!(history[1].provenance, Provenance::Simulated);
}

#[test]
fn evidence_unknown_belief_and_pair() {
    let tmp = TempStore::new("evidence-unknown");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_raw_chronicle(&store, "pass.one", 1);

    create_belief(
        &store,
        &id("belief.memory.witness"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Citation against a belief that does not exist.
    assert!(matches!(
        append_belief_evidence(
            &store,
            &id("belief.memory.ghost"),
            "pass.one",
            1,
            Provenance::Observed,
        ),
        Err(BeliefError::UnknownBelief { id }) if id == "belief.memory.ghost"
    ));

    // Citation against a chronicle pair with no row (write-time gate —
    // evidence can only cite live chronicle records).
    assert!(matches!(
        append_belief_evidence(
            &store,
            &id("belief.memory.witness"),
            "pass.ghost",
            9,
            Provenance::Observed,
        ),
        Err(BeliefError::UnknownChronicleEvidence { pass_id, step_seq })
            if pass_id == "pass.ghost" && step_seq == 9
    ));
}

#[test]
fn evidence_bad_provenance_raw() {
    let tmp = TempStore::new("evidence-bad-prov");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    create_belief(
        &store,
        &id("belief.memory.corrupt"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");

    // Risk 5 (T2 QA deviation-4 precedent): the write API takes a
    // TYPED Provenance, so a bad token is unrepresentable at write —
    // a raw SQL seed is the ONLY firing site for BadEvidence, and it
    // refuses loudly naming the raw cell.
    store
        .query(
            "INSERT INTO belief_evidence \
             (belief_id, seq, pass_id, step_seq, provenance) \
             VALUES (?, ?, ?, ?, ?)",
            &[
                Value::Text("belief.memory.corrupt".to_string()),
                Value::Integer(1),
                Value::Text("pass.one".to_string()),
                Value::Integer(1),
                Value::Text("witnessed".to_string()),
            ],
        )
        .expect("raw-seed corrupt evidence row");
    assert!(matches!(
        evidence_for_belief(&store, &id("belief.memory.corrupt")),
        Err(BeliefError::BadEvidence { raw }) if raw == "witnessed"
    ));
    // The corrupt row poisons every full-record read path.
    assert!(matches!(
        list_beliefs(&store, None),
        Err(BeliefError::BadEvidence { .. })
    ));
}

#[test]
fn evidence_insert_only_contract() {
    // D3 grep-level guarantee, asserted at test time: NO UPDATE and NO
    // DELETE over `belief_evidence` ANYWHERE in the crate source —
    // the table is append-only by construction (retirement orphans
    // evidence rows exactly like edges orphans edge_evolution rows).
    // Also: exactly ONE writer — `INSERT INTO belief_evidence` appears
    // once (the append_belief_evidence DAL).
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    walk(&src, &mut files);
    assert!(!files.is_empty(), "src tree must be scanned");
    let mut inserts = 0usize;
    for path in files {
        let text = fs::read_to_string(&path).expect("read source file");
        for needle in ["UPDATE belief_evidence", "DELETE FROM belief_evidence"] {
            assert!(
                !text.contains(needle),
                "{} must not contain `{needle}` (D3 insert-only guarantee)",
                path.display()
            );
        }
        inserts += text.matches("INSERT INTO belief_evidence").count();
    }
    assert_eq!(
        inserts, 1,
        "exactly one INSERT writer over belief_evidence (append_belief_evidence)"
    );
}

// --- visibility (§1.6 tag on the record itself) ------------------------------------

#[test]
fn visibility_audience_filtering() {
    let tmp = TempStore::new("visibility-filter");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    create_belief(
        &store,
        &id("belief.public.open"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create public");
    create_belief(
        &store,
        &id("belief.secret.hidden"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Uncertain,
        None,
        Visibility::Gm,
    )
    .expect("create gm");

    // Unfiltered reads see everything (GM authority).
    assert_eq!(list_beliefs(&store, None).expect("list all").len(), 2);
    // A player audience sees ONLY the player-facing record (the tag
    // lives on the belief record itself — §1.6).
    let player_view = list_beliefs(&store, Some(Visibility::Player)).expect("list player");
    assert_eq!(player_view.len(), 1);
    assert_eq!(player_view[0].id, id("belief.public.open"));
    assert!(
        get_belief(
            &store,
            &id("belief.secret.hidden"),
            Some(Visibility::Player)
        )
        .expect("get")
        .is_none()
    );
    assert!(
        get_belief(&store, &id("belief.secret.hidden"), Some(Visibility::Gm))
            .expect("get")
            .is_some()
    );
    // Views filter identically (D5).
    let held = beliefs_held_by_holder(&store, &alice, Some(Visibility::Player)).expect("view");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, id("belief.public.open"));
}

#[test]
fn visibility_bad_raw() {
    let tmp = TempStore::new("visibility-bad");
    let store = tmp.create();

    // Corrupt visibility cell refuses LOUDLY on read (raw-seed
    // precedent; the write API takes a TYPED Visibility, so bad tokens
    // are unrepresentable at write).
    seed_raw_belief(
        &store,
        "belief.vis.corrupt",
        json!({ "kind": "char", "id": "char.npc.alice" }),
        "char.npc.alice",
        "held",
        "secret",
    );
    assert!(matches!(
        get_belief(&store, &id("belief.vis.corrupt"), None),
        Err(BeliefError::BadVisibility { raw }) if raw == "secret"
    ));
    assert!(matches!(
        list_beliefs(&store, None),
        Err(BeliefError::BadVisibility { .. })
    ));
}

// --- retirement (§1.8: hard delete + tombstone; retired ≠ missing) -----------------

#[test]
fn retirement_deletes_tombstones() {
    let tmp = TempStore::new("retire-basic");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_raw_chronicle(&store, "pass.one", 1);

    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");
    append_belief_evidence(
        &store,
        &id("belief.conviction.trust"),
        "pass.one",
        1,
        Provenance::Observed,
    )
    .expect("cite evidence");

    let belief = id("belief.conviction.trust");
    retire_belief(&store, &belief).expect("retire");

    // Row gone, tombstone present with the FIXED recorded reason.
    assert!(
        get_belief(&store, &belief, None)
            .expect("get retired")
            .is_none()
    );
    assert_eq!(
        tombstone::get(&store, &belief)
            .expect("tombstone")
            .as_deref(),
        Some("belief retired")
    );

    // Evidence rows are NOT deleted (D3 insert-only — retirement
    // orphans them exactly like retire_edge orphans edge_evolution):
    // the history survives as an orphaned append-only record.
    let history = evidence_for_belief(&store, &belief).expect("orphaned history");
    assert_eq!(history.len(), 1);
}

#[test]
fn retirement_unknown_refuses() {
    let tmp = TempStore::new("retire-unknown");
    let store = tmp.create();

    // Unknown id refuses with the named error and mints NO tombstone —
    // otherwise a ref to a never-existent id would misclassify
    // Retired instead of Missing (§1.2; retired ≠ missing).
    assert!(matches!(
        retire_belief(&store, &id("belief.conviction.ghost")),
        Err(BeliefError::UnknownBelief { id }) if id == "belief.conviction.ghost"
    ));
    assert!(
        tombstone::get(&store, &id("belief.conviction.ghost"))
            .expect("tombstone")
            .is_none()
    );
}

#[test]
fn retirement_invisible_and_recreate() {
    let tmp = TempStore::new("retire-invisible");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");
    retire_belief(&store, &id("belief.conviction.trust")).expect("retire");

    // Retired rows are invisible everywhere (retirement deletes).
    assert!(list_beliefs(&store, None).expect("list").is_empty());
    assert!(
        beliefs_held_by_holder(&store, &alice, None)
            .expect("view")
            .is_empty()
    );
    assert!(
        beliefs_about_subject(&store, &BeliefSubject::Char(bob.clone()), None)
            .expect("view")
            .is_empty()
    );

    // The PK is freed: a fresh belief may take the retired id.
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob),
        &alice,
        BeliefStance::Uncertain,
        None,
        Visibility::Player,
    )
    .expect("recreate");
    assert_eq!(list_beliefs(&store, None).expect("list").len(), 1);
}

// --- believed-by views (D5: over belief RECORDS, never the §4.2 JSON) --------------

#[test]
fn view_beliefs_about_subject() {
    let tmp = TempStore::new("view-subject");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");

    // Several holders, one subject — "who believes X" resolves over
    // belief records (NOT the edges believed_by JSON — T3-b).
    for (raw, holder, stance, vis) in [
        (
            "belief.sub.a",
            &alice,
            BeliefStance::Held,
            Visibility::Player,
        ),
        (
            "belief.sub.b",
            &bob,
            BeliefStance::Disbelieved,
            Visibility::Gm,
        ),
        (
            "belief.sub.c",
            &guild,
            BeliefStance::Uncertain,
            Visibility::Player,
        ),
    ] {
        create_belief(
            &store,
            &id(raw),
            &BeliefSubject::Char(bob.clone()),
            holder,
            stance,
            None,
            vis,
        )
        .expect("create");
    }
    // A belief about a DIFFERENT subject never appears.
    create_belief(
        &store,
        &id("belief.sub.other"),
        &BeliefSubject::Char(alice.clone()),
        &bob,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create other");

    let view =
        beliefs_about_subject(&store, &BeliefSubject::Char(bob.clone()), None).expect("view");
    let ids: Vec<String> = view.iter().map(|b| b.id.as_str().to_string()).collect();
    assert_eq!(ids, ["belief.sub.a", "belief.sub.b", "belief.sub.c"]);
    // Audience-filtered like list_beliefs (D5).
    let player_view =
        beliefs_about_subject(&store, &BeliefSubject::Char(bob), Some(Visibility::Player))
            .expect("view");
    assert_eq!(player_view.len(), 2);

    // T3-b headline (brief area 8 item 1): `beliefs_about_subject` over
    // an `rel.edge.*` anchor follows the belief RECORDS, NOT the §4.2
    // believed_by JSON. Seed an edge whose witness list DISAGREES with
    // the belief record: the JSON names dave as a witness (who holds NO
    // belief at all), but the authoritative belief record's holder is
    // alice. A JSON-driven implementation would resolve the edge's
    // believed_by to dave and return an EMPTY view; the record-driven
    // view returns alice's record instead.
    let carol = seed_char(&store, "char.npc.carol", "Carol");
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let edge = id("rel.edge.witness-disagree");
    create_edge(
        &store,
        &edge,
        "witness-disagreement",
        &alice,
        &carol,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        std::slice::from_ref(&dave), // believed_by JSON names dave
    )
    .expect("seed edge");
    create_belief(
        &store,
        &id("belief.sub.edge-record"),
        &BeliefSubject::Edge(edge.clone()),
        &alice, // record holder is alice, NOT the JSON witness
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create edge belief");

    let edge_view = beliefs_about_subject(&store, &BeliefSubject::Edge(edge), None).expect("view");
    assert_eq!(
        edge_view.len(),
        1,
        "the view follows the RECORD, not the JSON witness"
    );
    assert_eq!(edge_view[0].id, id("belief.sub.edge-record"));
    assert_eq!(
        edge_view[0].holder,
        id("char.npc.alice"),
        "the record's holder (alice) wins over the JSON witness (dave)"
    );
}

#[test]
fn view_beliefs_held_by_holder() {
    let tmp = TempStore::new("view-holder");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let carol = seed_char(&store, "char.npc.carol", "Carol");

    // "What does H believe" — deterministic belief_id order, full
    // records incl. evidence.
    for raw in ["belief.hold.z", "belief.hold.a", "belief.hold.m"] {
        create_belief(
            &store,
            &id(raw),
            &BeliefSubject::Char(bob.clone()),
            &alice,
            BeliefStance::Held,
            None,
            Visibility::Player,
        )
        .expect("create");
    }
    // A DIFFERENT holder's belief never appears in alice's view.
    create_belief(
        &store,
        &id("belief.hold.other"),
        &BeliefSubject::Char(bob),
        &carol,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create other-holder belief");

    let view = beliefs_held_by_holder(&store, &alice, None).expect("view");
    assert_eq!(view.len(), 3);
    let ids: Vec<String> = view.iter().map(|b| b.id.as_str().to_string()).collect();
    assert_eq!(ids, ["belief.hold.a", "belief.hold.m", "belief.hold.z"]);
}

#[test]
fn view_org_first_class_and_bad_domain() {
    let tmp = TempStore::new("view-org");
    let store = tmp.create();
    let guild = seed_org(&store, "org.faction.guild", "The Guild");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Org-level beliefs are first-class (§5.3 L897-899): an institution
    // "believes" through its own record, resolved by the same view.
    create_belief(
        &store,
        &id("belief.org.creed"),
        &BeliefSubject::Char(bob.clone()),
        &guild,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create org belief");
    let view = beliefs_held_by_holder(&store, &guild, None).expect("view");
    assert_eq!(view.len(), 1);
    assert_eq!(view[0].holder, guild);

    // Non char/org holder domain refuses with the named error (the view
    // surface re-checks the domain, like every other read entry).
    assert!(matches!(
        beliefs_held_by_holder(&store, &id("item.catalog.sword"), None),
        Err(BeliefError::BadHolder { raw }) if raw == "item.catalog.sword"
    ));
}

// --- dangling report (two-pass; retired ≠ missing; exclusions named) ---------------

#[test]
fn dangling_live_never_appears() {
    let tmp = TempStore::new("dangling-live");
    let store = tmp.create();
    scope_fixture(&store);
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");
    seed_raw_item(&store, "item.catalog.sword");
    let edge = seed_edge(&store, "rel.edge.alice-bob", &alice, &bob);
    seed_raw_chronicle(&store, "pass.one", 1);

    // One belief per liveness-gated subject kind, all refs live.
    let subjects = [
        BeliefSubject::Char(bob.clone()),
        BeliefSubject::Org(guild.clone()),
        BeliefSubject::Edge(edge),
        BeliefSubject::Item(id("item.catalog.sword")),
        BeliefSubject::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 1,
        },
    ];
    for (i, subject) in subjects.into_iter().enumerate() {
        create_belief(
            &store,
            &id(&format!("belief.live.{}", (b'a' + i as u8) as char)),
            &subject,
            &alice,
            BeliefStance::Held,
            Some(&id("scope.region.theland")),
            Visibility::Player,
        )
        .expect("create");
    }

    // Every ref resolves → empty report, and rendering is deterministic
    // (sorted by (status, id); same store → same bytes, twice).
    let report = dangling_report(&store).expect("report");
    assert!(report.entries.is_empty(), "{:?}", report.render());
    let first = report.render();
    let second = dangling_report(&store).expect("report again").render();
    assert_eq!(first, second);
}

#[test]
fn dangling_retired_vs_missing() {
    let tmp = TempStore::new("dangling-retired");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let gone = seed_char(&store, "char.npc.gone", "Gone");

    // Retired AFTER belief creation → reports `retired` (the tombstone
    // index classifies; retirement deletes the row but not the memory).
    create_belief(
        &store,
        &id("belief.dangling.holder-retired"),
        &BeliefSubject::Char(bob.clone()),
        &dave,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");
    // A belief whose SUBJECT retires after creation.
    create_belief(
        &store,
        &id("belief.dangling.subject-retired"),
        &BeliefSubject::Char(gone.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");
    retire_character(&store, &dave, "fixture").expect("retire dave");
    retire_character(&store, &gone, "fixture").expect("retire gone");

    // NEVER-existing refs can only enter via raw seed (the create gate
    // refuses them) → report `missing` (retired ≠ missing, §1.2).
    seed_raw_belief(
        &store,
        "belief.dangling.ghost-holder",
        json!({ "kind": "char", "id": "char.npc.alice" }),
        "char.npc.ghost",
        "held",
        "player",
    );
    seed_raw_belief(
        &store,
        "belief.dangling.ghost-subject",
        json!({ "kind": "char", "id": "char.npc.ghost" }),
        "char.npc.alice",
        "held",
        "player",
    );

    let rendered = dangling_report(&store).expect("report").render();
    assert!(
        rendered.contains("- char.npc.dave: retired\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- char.npc.gone: retired\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- char.npc.ghost: missing\n"),
        "{rendered}"
    );
    // Live refs never appear (holder alice, subject bob).
    assert!(!rendered.contains("char.npc.alice"), "{rendered}");
    assert!(!rendered.contains("char.npc.bob"), "{rendered}");
    // Deterministic: same store → same bytes, twice.
    assert_eq!(
        rendered,
        dangling_report(&store).expect("report again").render()
    );
}

#[test]
fn dangling_excluded_kinds() {
    let tmp = TempStore::new("dangling-excluded");
    let store = tmp.create();
    scope_fixture(&store);
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let guild = seed_org(&store, "org.faction.guild", "The Guild");
    seed_raw_chronicle(&store, "pass.one", 1);

    // The EXCLUDED ref classes (named in `dangling_report` docs):
    // chronicle PK pairs (not EntityIds — write-time gated, T3-e),
    // pred (grammar-only at T3 — T3-f), scope_anchor (write-time
    // gated, no retirement channel). rep JOINED the report at the T4
    // flip of tension T3-a (liveness-gated at write) — the T3 rep
    // exclusion inverts below, it is not deleted. With every OTHER
    // ref live, the report is EMPTY even though these beliefs exist.
    create_belief(
        &store,
        &id("belief.excl.chronicle"),
        &BeliefSubject::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 1,
        },
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create chronicle");
    // rep: LIVE at write (the gate demands it) — silent while live.
    let rep = id("rep.reputation.alice");
    create_rep(&store, &rep, &alice, &guild, Visibility::Player).expect("create rep");
    create_belief(
        &store,
        &id("belief.excl.rep"),
        &BeliefSubject::Rep(rep.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create rep");
    create_belief(
        &store,
        &id("belief.excl.pred"),
        &BeliefSubject::Pred(id("pred.predicate.ghost")),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create pred");
    create_belief(
        &store,
        &id("belief.excl.scope"),
        &BeliefSubject::Char(id("char.npc.alice")),
        &alice,
        BeliefStance::Held,
        Some(&id("scope.region.theland")),
        Visibility::Player,
    )
    .expect("create scoped");

    let rendered = dangling_report(&store).expect("report").render();
    assert!(rendered.is_empty(), "{rendered}");
    assert!(!rendered.contains("rep."), "{rendered}");
    assert!(!rendered.contains("pred."), "{rendered}");
    assert!(!rendered.contains("scope."), "{rendered}");

    // T4 flip: rep refs PARTICIPATE — retired → Retired (the lifecycle
    // route: create → retire), missing → Missing (raw-seeded past the
    // write gate, raw-seed precedent) — named distinctly (§1.2).
    retire_rep(&store, &rep).expect("retire rep");
    seed_raw_belief(
        &store,
        "belief.excl.rep-ghost",
        BeliefSubject::Rep(id("rep.reputation.ghost")).to_json(),
        "char.npc.alice",
        "held",
        "player",
    );
    let report = dangling_report(&store).expect("report");
    assert_eq!(report.entries.len(), 2, "{}", report.render());
    let status = |raw: &str| {
        report
            .entries
            .iter()
            .find(|e| e.id.as_str() == raw)
            .map(|e| e.status)
    };
    assert_eq!(status("rep.reputation.alice"), Some(RefStatus::Retired));
    assert_eq!(status("rep.reputation.ghost"), Some(RefStatus::Missing));
    // Determinism: repeated runs are byte-equal.
    assert_eq!(
        report.render(),
        dangling_report(&store).expect("report again").render()
    );
}

// --- cross-cutting ------------------------------------------------------------------

#[test]
fn list_deterministic_order() {
    let tmp = TempStore::new("list-order");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Insert out of order; reads are deterministic belief_id order
    // (no wall-clock dependence anywhere — §testing).
    for raw in ["belief.order.z", "belief.order.a", "belief.order.m"] {
        create_belief(
            &store,
            &id(raw),
            &BeliefSubject::Char(bob.clone()),
            &alice,
            BeliefStance::Held,
            None,
            Visibility::Player,
        )
        .expect("create");
    }
    let first = list_beliefs(&store, None).expect("list");
    let ids: Vec<String> = first.iter().map(|b| b.id.as_str().to_string()).collect();
    assert_eq!(ids, ["belief.order.a", "belief.order.m", "belief.order.z"]);
    let second = list_beliefs(&store, None).expect("list again");
    assert_eq!(first, second);
}

#[test]
fn gate_order_id_first() {
    let tmp = TempStore::new("gate-order");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // D6 validation order: id domain → duplicate guard → subject →
    // holder → scope. A bad id domain wins over EVERY later gate.
    assert!(matches!(
        create_belief(
            &store,
            &id("char.npc.alice"),
            &BeliefSubject::Char(id("char.npc.ghost")),
            &id("char.npc.ghost"),
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::BadBeliefId { .. })
    ));

    // The duplicate guard runs BEFORE the subject/holder gates: a
    // re-create of an existing id with dead refs is still Duplicate.
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create");
    assert!(matches!(
        create_belief(
            &store,
            &id("belief.conviction.trust"),
            &BeliefSubject::Char(id("char.npc.ghost")),
            &id("char.npc.ghost"),
            BeliefStance::Held,
            None,
            Visibility::Player,
        ),
        Err(BeliefError::DuplicateBelief { .. })
    ));
}
