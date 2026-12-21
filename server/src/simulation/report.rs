//! Post-tick awareness digest (0010-T13, spec §5.3 + §7.8 + §1.6): the
//! PURE builder + reader-side filter behind the tick's `sim.report` row.
//!
//! Structure:
//!
//! * [`build_awareness_digest`] — the PURE awareness check: folds the
//!   driver-preloaded PC belief set (§5.3) + the pass's cited
//!   anchoring-conflict refs into a deterministic, visibility-tagged
//!   [`AwarenessDigest`]. ZERO store access, no wall clock, no model
//!   (the driver preloads; stage purity keeps the tick stages pure over
//!   the context — the T9 seam option-(a) pattern).
//! * [`digest_items_for_audience`] — the reader-side visibility filter
//!   (P3: the stored report row carries EVERY digest item tagged; the
//!   audience filter runs at READ time — §1.1 "present and tagged,
//!   never absent").
//!
//! Digest items are CITATIONS, never new records (P2/AC11): every item
//! carries a chronicle trace ref `{pass_id}#{step_seq}` (an evidence
//! link's or a chronicle-subject belief's) — a belief WITHOUT a
//! chronicle trace is skipped, so "each digest item carries a chronicle
//! trace" holds by construction. Provenance weighting (§7.8) is
//! observable: an item's provenance tag is the STRONGEST provenance
//! among its evidence citations (Observed > Authored > Simulated).

use serde::{Deserialize, Serialize};

use crate::beliefs::{Belief, BeliefSubject};
use crate::chronicle::{Provenance, Visibility, record_id};

// --- digest vocabulary (0010-T13) -----------------------------------------------

/// The CLOSED digest-item kind tokens (P2: no new id domains — kinds are
/// plain string tokens, refs are citations).
pub const KIND_BELIEF: &str = "belief";
pub const KIND_ANCHORING_CONFLICT: &str = "anchoring_conflict";

/// One digest item (0010-T13): a visibility-tagged CHRONICLE TRACE
/// citation. Never a record — `trace_ref` cites an existing `(pass_id,
/// step_seq)` chronicle slot (evidence link or chronicle-subject belief);
/// the `#anchoring`-suffixed conflict-row ids cite the T12 conflict rows
/// as-is (F3: pending-commit refs are fine — refs are citations).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DigestItem {
    /// The chronicle trace reference `{pass_id}#{step_seq}` (or a
    /// conflict row's `{pass_id}#{step_seq}#anchoring` id) — the item's
    /// traceability anchor (AC9).
    pub trace_ref: String,
    /// The item's visibility tag (§1.6): beliefs carry their own tag;
    /// anchoring-conflict items are GM-side (F9-lite).
    pub visibility: Visibility,
    /// The provenance-weighting tag (§7.8, P6): the STRONGEST provenance
    /// among the belief's evidence citations (a chronicle-subject belief
    /// without evidence is tagged [`Provenance::Authored`] — the belief
    /// record itself is authored content; the subject's own provenance
    /// does not ride the belief).
    pub provenance: Provenance,
    /// The CLOSED kind token: [`KIND_BELIEF`] | [`KIND_ANCHORING_CONFLICT`].
    pub kind: String,
}

/// The awareness digest (0010-T13 §0): the visibility-tagged item set +
/// the deterministic awareness string (F9-lite: `awareness` stays a
/// deterministic string, never a model artifact).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AwarenessDigest {
    /// The digest items, sorted by `(kind, trace_ref)` (P6: sorted refs;
    /// `sort_by` is stable, so the caller's deterministic input order —
    /// DAL belief_id order — breaks exact ties).
    pub items: Vec<DigestItem>,
    /// The deterministic awareness summary string (no wall clock).
    pub awareness: String,
}

// --- the PURE builder (0010-T13 §5.3/§7.8) ---------------------------------------

/// Build the awareness digest for one audience (the PURE awareness
/// check): belief items from the PC's preloaded belief set, conflict
/// items from the cited refs, then the audience filter + the deterministic
/// sort. TOTAL and deterministic: no store, no clock, no model, no ids
/// minted (P2/P4).
///
/// Belief items: an item is emitted ONLY when a chronicle trace is
/// resolvable — the LAST evidence link (max `seq`; evidence is
/// append-ordered) else a [`BeliefSubject::Chronicle`] subject — else the
/// belief is SKIPPED (every digest item carries a chronicle trace, AC9).
pub fn build_awareness_digest(
    beliefs: &[Belief],
    conflict_refs: &[String],
    audience: Visibility,
) -> AwarenessDigest {
    let mut items: Vec<DigestItem> = Vec::new();
    for belief in beliefs {
        // (a) trace ref + provenance weighting (§7.8): evidence wins;
        //     the chronicle-subject fallback is the no-evidence trace.
        let (trace_ref, provenance) = match last_evidence(belief) {
            Some(link) => (
                record_id(&link.pass_id, link.step_seq),
                strongest_provenance(belief),
            ),
            None => match &belief.subject {
                BeliefSubject::Chronicle { pass_id, step_seq } => (
                    format!("{pass_id}#{step_seq}"),
                    Provenance::Authored, // recorded comment: see DigestItem
                ),
                // No chronicle trace ⇒ skipped (AC9 by construction).
                _ => continue,
            },
        };
        items.push(DigestItem {
            trace_ref,
            visibility: belief.visibility,
            provenance,
            kind: KIND_BELIEF.to_string(),
        });
    }
    // (b) conflict items: GM-side citations (F9-lite) of the T12
    //     anchoring-conflict rows — cited, never duplicated. Production
    //     passes an empty set (the tick path cannot mint them; see
    //     `T13SeamInputs::conflict_refs`); tests inject through the seam.
    for reference in conflict_refs {
        items.push(DigestItem {
            trace_ref: reference.clone(),
            visibility: Visibility::Gm,
            provenance: Provenance::Authored,
            kind: KIND_ANCHORING_CONFLICT.to_string(),
        });
    }
    // (c) the audience filter (§1.6): present-and-tagged, never absent —
    //     the stored row keeps the FULL set (the driver builds for the
    //     GM audience); this filter backs the per-audience builds + T-a.
    let kept: Vec<DigestItem> = items
        .into_iter()
        .filter(|item| item.visibility.visible_to_audience(audience))
        .collect();
    // (d) the deterministic order (P6: sorted refs).
    let mut kept = kept;
    kept.sort_by(|a, b| (&a.kind, &a.trace_ref).cmp(&(&b.kind, &b.trace_ref)));
    let n_beliefs = kept.iter().filter(|item| item.kind == KIND_BELIEF).count();
    let n_conflicts = kept.len() - n_beliefs;
    // (e) the deterministic awareness string (F9-lite).
    let awareness = format!(
        "awareness digest: {} item(s), audience {} ({} belief, {} anchoring-conflict)",
        kept.len(),
        audience_token(audience),
        n_beliefs,
        n_conflicts,
    );
    AwarenessDigest {
        items: kept,
        awareness,
    }
}

/// The reader-side visibility filter (P3): `None` = unfiltered (the GM
/// view — the stored row's own set), `Some(a)` = the items visible to
/// audience `a` (a player read excludes GM-tagged items, AC9/T-d).
pub fn digest_items_for_audience(
    items: &[DigestItem],
    audience: Option<Visibility>,
) -> Vec<DigestItem> {
    match audience {
        None => items.to_vec(),
        Some(audience) => items
            .iter()
            .filter(|item| item.visibility.visible_to_audience(audience))
            .cloned()
            .collect(),
    }
}

// --- helpers (private) ------------------------------------------------------------

/// The LAST evidence link (max `seq` — evidence is append-ordered;
/// `max_by_key` keeps the first max on ties, so the result is a
/// deterministic function of the input order).
fn last_evidence(belief: &Belief) -> Option<&crate::beliefs::BeliefEvidenceLink> {
    belief.evidence.iter().max_by_key(|link| link.seq)
}

/// The provenance-weighting rule (§7.8, P6): Observed > Authored >
/// Simulated; the item carries the STRONGEST provenance among the
/// belief's evidence citations (observed/authored evidence outweighs a
/// simulated one — the weighting is observable in the digest output).
fn strongest_provenance(belief: &Belief) -> Provenance {
    belief
        .evidence
        .iter()
        .map(|link| evidence_weight(link.provenance))
        .max()
        .map(|weight| match weight {
            2 => Provenance::Observed,
            1 => Provenance::Authored,
            _ => Provenance::Simulated,
        })
        // Unreachable for a called-with-evidence item, but total: the
        // no-evidence fallback never consults this fn.
        .unwrap_or(Provenance::Authored)
}

fn evidence_weight(provenance: Provenance) -> u8 {
    match provenance {
        Provenance::Observed => 2,
        Provenance::Authored => 1,
        Provenance::Simulated => 0,
    }
}

fn audience_token(audience: Visibility) -> &'static str {
    match audience {
        Visibility::Gm => "gm",
        Visibility::Player => "player",
    }
}

// --- unit tests (0010-T13 §6: T-a visibility, T-b trace resolution,
// T-d determinism) -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beliefs::{BeliefEvidenceLink, BeliefStance};
    use crate::ids::EntityId;

    /// A minimal belief fixture (the PURE builder reads only subject,
    /// visibility, and evidence — the other fields are inert here).
    fn belief(
        id: &str,
        holder: &str,
        subject: BeliefSubject,
        visibility: Visibility,
        evidence: Vec<BeliefEvidenceLink>,
    ) -> Belief {
        Belief {
            id: EntityId::parse(id).expect("valid fixture id"),
            subject,
            holder: EntityId::parse(holder).expect("valid fixture holder"),
            stance: BeliefStance::Held,
            scope_anchor: None,
            visibility,
            evidence,
        }
    }

    fn link(seq: i64, pass_id: &str, step_seq: i64, provenance: Provenance) -> BeliefEvidenceLink {
        BeliefEvidenceLink {
            seq,
            pass_id: pass_id.to_string(),
            step_seq,
            provenance,
        }
    }

    fn chronicle_subject(pass_id: &str, step_seq: i64) -> BeliefSubject {
        BeliefSubject::Chronicle {
            pass_id: pass_id.to_string(),
            step_seq,
        }
    }

    /// T-a: the player-audience read excludes GM-tagged items; the GM
    /// audience sees everything; `None` is the unfiltered reader view.
    /// AC9: GM-only items are withheld from player audiences.
    #[test]
    fn player_audience_excludes_gm_tagged_items() {
        let player_belief = belief(
            "belief.one.one",
            "char.npc.baker",
            chronicle_subject("sim_tick_d1", 2),
            Visibility::Player,
            vec![],
        );
        let gm_belief = belief(
            "belief.two.two",
            "char.npc.baker",
            chronicle_subject("sim_tick_d1", 3),
            Visibility::Gm,
            vec![],
        );
        let beliefs = [player_belief, gm_belief];
        let conflicts = vec!["sim_tick_d1#5#anchoring".to_string()];

        // The GM-audience build (what the stored row carries) keeps all.
        let gm_digest = build_awareness_digest(&beliefs, &conflicts, Visibility::Gm);
        assert_eq!(gm_digest.items.len(), 3, "GM audience sees everything");

        // The player-audience build drops the GM belief AND the
        // GM-side conflict citation (F9-lite).
        let player_digest = build_awareness_digest(&beliefs, &conflicts, Visibility::Player);
        assert_eq!(
            player_digest.items.len(),
            1,
            "player audience keeps only player-facing items"
        );
        assert_eq!(player_digest.items[0].trace_ref, "sim_tick_d1#2");
        assert_eq!(player_digest.items[0].visibility, Visibility::Player);

        // The reader-side filter over the STORED (full) item set:
        // `None` = unfiltered (the GM view), `Some(Player)` = filtered.
        let all = digest_items_for_audience(&gm_digest.items, None);
        assert_eq!(all.len(), 3, "None audience is unfiltered");
        let player_view = digest_items_for_audience(&gm_digest.items, Some(Visibility::Player));
        assert_eq!(player_view.len(), 1, "player read excludes GM-tagged items");
        assert_eq!(player_view[0].trace_ref, "sim_tick_d1#2");

        // Conflict items are GM-side + Authored by construction (F9-lite).
        let conflict = gm_digest
            .items
            .iter()
            .find(|item| item.kind == KIND_ANCHORING_CONFLICT)
            .expect("conflict item");
        assert_eq!(conflict.visibility, Visibility::Gm);
        assert_eq!(conflict.provenance, Provenance::Authored);
        assert_eq!(conflict.trace_ref, "sim_tick_d1#5#anchoring");
    }

    /// T-b: chronicle trace resolution — the LAST evidence link (max
    /// `seq`) is the trace ref; a chronicle-subject belief without
    /// evidence falls back to its subject (tagged Authored); a belief
    /// with NO resolvable trace is skipped (every item carries a trace).
    #[test]
    fn chronicle_trace_resolution() {
        // Evidence wins: the max-seq link is the trace.
        let with_evidence = belief(
            "belief.one.one",
            "char.npc.baker",
            chronicle_subject("ignored", 0),
            Visibility::Player,
            vec![
                link(0, "sim_tick_d1", 1, Provenance::Simulated),
                link(2, "sim_tick_d1", 3, Provenance::Observed),
                link(1, "sim_tick_d1", 2, Provenance::Authored),
            ],
        );
        // No evidence + chronicle subject ⇒ subject is the trace.
        let subject_only = belief(
            "belief.two.two",
            "char.npc.baker",
            chronicle_subject("sim_tick_d2", 4),
            Visibility::Player,
            vec![],
        );
        // No evidence + non-chronicle subject ⇒ skipped (no trace).
        let untraceable = belief(
            "belief.three.three",
            "char.npc.baker",
            BeliefSubject::Char(EntityId::parse("char.npc.baker").expect("valid id")),
            Visibility::Player,
            vec![],
        );

        let digest = build_awareness_digest(
            &[with_evidence, subject_only, untraceable],
            &[],
            Visibility::Gm,
        );
        assert_eq!(
            digest.items.len(),
            2,
            "the untraceable belief is skipped, not emitted"
        );
        let evidence_item = digest
            .items
            .iter()
            .find(|item| item.provenance == Provenance::Observed)
            .expect("evidence-traced item");
        assert_eq!(
            evidence_item.trace_ref, "sim_tick_d1#3",
            "max-seq link wins"
        );
        let subject_item = digest
            .items
            .iter()
            .find(|item| item.trace_ref == "sim_tick_d2#4")
            .expect("subject-traced item");
        assert_eq!(
            subject_item.provenance,
            Provenance::Authored,
            "a chronicle-subject belief without evidence is Authored"
        );
    }

    /// T-b (holder-domain note): the PURE builder passes ANY holder
    /// through — the BadHolder gate lives at the DAL
    /// (`beliefs_held_by_holder`), not here. The builder never errors.
    #[test]
    fn holder_is_passthrough_the_gate_lives_at_the_dal() {
        // A non-PC holder (an NPC) passes through untouched; the tick
        // driver's preload is what scopes beliefs to the PC.
        let npc_belief = belief(
            "belief.one.one",
            "char.npc.baker",
            chronicle_subject("sim_tick_d1", 2),
            Visibility::Player,
            vec![],
        );
        let digest = build_awareness_digest(&[npc_belief], &[], Visibility::Gm);
        assert_eq!(digest.items.len(), 1, "any holder passes the pure builder");
    }

    /// §7.8 provenance weighting (P6): the item carries the STRONGEST
    /// provenance among its evidence citations (Observed > Authored >
    /// Simulated) — observable in the digest output.
    #[test]
    fn provenance_weighting_is_strongest_wins() {
        let mixed = belief(
            "belief.one.one",
            "char.npc.baker",
            chronicle_subject("ignored", 0),
            Visibility::Player,
            vec![
                link(0, "sim_tick_d1", 1, Provenance::Simulated),
                link(1, "sim_tick_d1", 2, Provenance::Authored),
                link(2, "sim_tick_d1", 3, Provenance::Simulated),
            ],
        );
        let digest = build_awareness_digest(&[mixed], &[], Visibility::Gm);
        assert_eq!(
            digest.items[0].provenance,
            Provenance::Authored,
            "authored evidence outweighs simulated"
        );

        let observed = belief(
            "belief.two.two",
            "char.npc.baker",
            chronicle_subject("ignored", 0),
            Visibility::Player,
            vec![link(0, "sim_tick_d1", 1, Provenance::Observed)],
        );
        let digest = build_awareness_digest(&[observed], &[], Visibility::Gm);
        assert_eq!(digest.items[0].provenance, Provenance::Observed);
    }

    /// T-d: deterministic order — items sort by `(kind, trace_ref)`,
    /// independent of input order; trace refs are citations, never
    /// minted ids (P2: no new id domains).
    #[test]
    fn deterministic_sort_and_citation_only_refs() {
        // Input order deliberately contradicts the sorted order.
        let first = belief(
            "belief.a.a",
            "char.npc.baker",
            chronicle_subject("sim_tick_d9", 9),
            Visibility::Player,
            vec![],
        );
        let second = belief(
            "belief.b.b",
            "char.npc.baker",
            chronicle_subject("sim_tick_d1", 1),
            Visibility::Player,
            vec![],
        );
        let conflicts = vec![
            "sim_tick_d5#5#anchoring".to_string(),
            "sim_tick_d2#2#anchoring".to_string(),
        ];
        let digest = build_awareness_digest(&[first, second], &conflicts, Visibility::Gm);
        let refs: Vec<&str> = digest.items.iter().map(|i| i.trace_ref.as_str()).collect();
        // Sorted by (kind, trace_ref): "anchoring_conflict" < "belief";
        // within a kind, lexicographic over the ref string.
        assert_eq!(
            refs,
            vec![
                "sim_tick_d2#2#anchoring",
                "sim_tick_d5#5#anchoring",
                "sim_tick_d1#1",
                "sim_tick_d9#9",
            ],
            "items sort by (kind, trace_ref)"
        );
        // Every trace ref is a citation of an input ref — no new ids.
        for item in &digest.items {
            assert!(
                item.trace_ref.starts_with("sim_tick_d"),
                "trace refs cite existing chronicle slots: {}",
                item.trace_ref
            );
        }
    }

    /// The deterministic awareness string (F9-lite): exact counts +
    /// audience token, no wall clock; empty inputs total cleanly.
    #[test]
    fn awareness_string_is_deterministic() {
        let empty = build_awareness_digest(&[], &[], Visibility::Gm);
        assert!(empty.items.is_empty());
        assert_eq!(
            empty.awareness,
            "awareness digest: 0 item(s), audience gm (0 belief, 0 anchoring-conflict)"
        );

        let player_belief = belief(
            "belief.one.one",
            "char.npc.baker",
            chronicle_subject("sim_tick_d1", 2),
            Visibility::Player,
            vec![],
        );
        let gm_build = build_awareness_digest(
            std::slice::from_ref(&player_belief),
            &["sim_tick_d1#5#anchoring".to_string()],
            Visibility::Gm,
        );
        assert_eq!(
            gm_build.awareness,
            "awareness digest: 2 item(s), audience gm (1 belief, 1 anchoring-conflict)"
        );
        let player_build = build_awareness_digest(
            &[player_belief],
            &["sim_tick_d1#5#anchoring".to_string()],
            Visibility::Player,
        );
        assert_eq!(
            player_build.awareness,
            "awareness digest: 1 item(s), audience player (1 belief, 0 anchoring-conflict)",
            "GM-side conflict citations never count for a player audience"
        );
    }
}
