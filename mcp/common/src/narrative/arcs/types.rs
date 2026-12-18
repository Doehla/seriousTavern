use crate::shared::ids::EntityId;

/// Status of a narrative arc (§5.1).
///
/// Frozen at creation: `create_arc` takes it as a parameter and
/// `update_arc` never touches the column — an arc's lifecycle state
/// is set when the arc is framed, and moving between statuses is a
/// narrative act owned by a later task, not by this DAL.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ArcStatus {
    Proposed,
    Active,
    Resolved,
    Abandoned,
}

impl ArcStatus {
    /// Parse a status token. Closed set — anything else is refused.
    pub fn parse(raw: &str) -> Option<ArcStatus> {
        match raw {
            "proposed" => Some(ArcStatus::Proposed),
            "active" => Some(ArcStatus::Active),
            "resolved" => Some(ArcStatus::Resolved),
            "abandoned" => Some(ArcStatus::Abandoned),
            _ => None,
        }
    }

    /// The canonical storage token for this status.
    pub fn as_str(&self) -> &'static str {
        match self {
            ArcStatus::Proposed => "proposed",
            ArcStatus::Active => "active",
            ArcStatus::Resolved => "resolved",
            ArcStatus::Abandoned => "abandoned",
        }
    }
}

/// One linked-event reference inside an arc's `linked_events` array
/// (§5.1). Discriminated by the `kind` tag:
///
/// * `chronicle` — a chronicle record, addressed by its
///   `(pass_id, step_seq)` PK pair. The derived chronicle row id
///   `{pass_id}#{step_seq}` is not an `EntityId` (it is not
///   domain-scoped), so chronicle links are carried as the pair, not
///   as a flattened string.
/// * `event` — a simulation event row, addressed by its `event.*`
///   id.
///
/// JSON shape (strict):
/// `{"kind":"chronicle","pass_id":"<str>","step_seq":<int>}` or
/// `{"kind":"event","id":"event.<slug>"}`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LinkedEventRef {
    Chronicle { pass_id: String, step_seq: i64 },
    Event(EntityId),
}

impl LinkedEventRef {
    /// Strict JSON parse. Unknown `kind` tags, missing keys, and
    /// wrong-typed values all refuse — corrupt cells must never
    /// decode silently.
    pub fn from_json(v: &serde_json::Value) -> Result<LinkedEventRef, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| format!("linked-event entry is not an object: {v}"))?;
        let kind = obj
            .get("kind")
            .and_then(|k| k.as_str())
            .ok_or_else(|| format!("linked-event entry lacks a `kind` tag: {v}"))?;
        match kind {
            "chronicle" => {
                let pass_id = obj
                    .get("pass_id")
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| format!("chronicle linked-event entry lacks `pass_id`: {v}"))?;
                let step_seq = obj
                    .get("step_seq")
                    .and_then(|s| s.as_i64())
                    .ok_or_else(|| {
                        format!("chronicle linked-event entry lacks integer `step_seq`: {v}")
                    })?;
                Ok(LinkedEventRef::Chronicle {
                    pass_id: pass_id.to_string(),
                    step_seq,
                })
            }
            "event" => {
                let raw = obj
                    .get("id")
                    .and_then(|i| i.as_str())
                    .ok_or_else(|| format!("event linked-event entry lacks `id`: {v}"))?;
                EntityId::parse(raw)
                    .map(LinkedEventRef::Event)
                    .map_err(|e| format!("bad `id` in event linked-event entry: {e}"))
            }
            other => Err(format!("unknown linked-event kind `{other}`")),
        }
    }

    /// Serialize to the strict JSON shape.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            LinkedEventRef::Chronicle { pass_id, step_seq } => serde_json::json!({
                "kind": "chronicle",
                "pass_id": pass_id,
                "step_seq": step_seq,
            }),
            LinkedEventRef::Event(id) => serde_json::json!({
                "kind": "event",
                "id": id.as_str(),
            }),
        }
    }
}

impl std::fmt::Display for LinkedEventRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkedEventRef::Chronicle { pass_id, step_seq } => {
                write!(f, "chronicle:{pass_id}#{step_seq}")
            }
            LinkedEventRef::Event(id) => write!(f, "event:{}", id.as_str()),
        }
    }
}

/// A narrative arc record (§5.1).
///
/// All reference columns (`stakes`, `participants`, `linked_events`)
/// are ordered JSON arrays — insertion order is the narrative's own
/// ordering, duplicates are allowed, and order survives round-trips.
/// `scope_anchor` is nullable (liveness-gated when present);
/// `chapter_ref` is a nullable `chapter.*` GRAMMAR-ONLY seam (no
/// existence gate — 0008-D6).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Arc {
    pub id: EntityId,
    pub status: ArcStatus,
    pub stakes: Vec<EntityId>,
    pub participants: Vec<EntityId>,
    pub linked_events: Vec<LinkedEventRef>,
    pub scope_anchor: Option<EntityId>,
    pub chapter_ref: Option<EntityId>,
    pub visibility: crate::shared::visibility::Visibility,
}
