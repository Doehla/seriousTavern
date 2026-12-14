//! §6.3 record types: the closed [`UnitKind`] discriminator and the
//! four table shapes (fields per the DDL in `dal.rs`, D-1..D-4).

/// The closed `unit_kind` discriminator (§6.3:1195-96): chat/lore/
/// summary plug in without schema change. T3 ships `lore` + `summary`;
/// `chat` is RESERVED (D1 deferral, 0009:40 — no chat table yet), so
/// [`UnitKind::parse`] refuses it until T5+ opens the vocabulary.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UnitKind {
    /// A lore record (`lore.*` ids, store/lore.rs:53-54).
    Lore,
    /// A summary tier record (`{pass_id}#{step_seq}` derived ids, D-3).
    Summary,
}

impl UnitKind {
    /// Parse a kind token. Closed set — anything else (including the
    /// reserved `chat`) is refused (ThreadStatus::parse precedent).
    pub fn parse(raw: &str) -> Option<UnitKind> {
        match raw {
            "lore" => Some(UnitKind::Lore),
            "summary" => Some(UnitKind::Summary),
            _ => None,
        }
    }

    /// The canonical storage token for this kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            UnitKind::Lore => "lore",
            UnitKind::Summary => "summary",
        }
    }
}

/// One embedding row (D-1): the vector as a JSON array of f32 in TEXT,
/// `dim` pinned at first write per store, `content_hash` the sha256 hex
/// of the unit's source text (backfill idempotency key).
#[derive(Clone, PartialEq, Debug)]
pub struct Embedding {
    /// Which table the unit lives in (`lore`/`summary`).
    pub kind: UnitKind,
    /// The unit id within that kind (lore id, summary id, …).
    pub id: String,
    /// sha256 hex of the source text at embedding time.
    pub content_hash: String,
    /// Vector length — equals [`Self::vector`].len() on every stored
    /// row (strict read guard); pinned store-wide at first write.
    pub dim: usize,
    /// The vector itself (f32, JSON round-trip exact).
    pub vector: Vec<f32>,
}

/// One salience row (D-2 side table): a mutable derived score,
/// recomputable from chronicle (AC5). `scored_day` is pass-injected —
/// no wall clock anywhere (D4).
#[derive(Clone, PartialEq, Debug)]
pub struct Salience {
    /// Which table the unit lives in.
    pub kind: UnitKind,
    /// The unit id within that kind.
    pub id: String,
    /// Salience score (constants owned by T5, D5).
    pub score: f64,
    /// In-game day the score was computed (pass-injected).
    pub scored_day: i64,
}

/// One summary tier record (D-3): tier 1–3 only (tier 0 = chronicle,
/// no rows). `summary_id` is caller-derived `{pass_id}#{step_seq}`
/// (chronicle record-id pattern, A3 — no new ID domain). `source_ids`
/// is JSON-array provenance: chronicle ids (tier 1) or lower-tier
/// summary ids (tier 2/3) — drill-down to tier 0 always possible (AC6).
#[derive(Clone, PartialEq, Debug)]
pub struct SummaryRecord {
    /// Derived `{pass_id}#{step_seq}` (PK).
    pub summary_id: String,
    /// Tier 1–3 (validated in code, [`MemoryError::BadTier`]).
    pub tier: i64,
    /// Nullable scene anchor for tier-3 loading (§6.5:1278-80).
    pub scope: Option<String>,
    /// The summary text (embedded as unit_kind='summary', §6.4:1232-33).
    pub content: String,
    /// sha256 hex of `content` (backfill idempotency).
    pub content_hash: String,
    /// Provenance ids (chronicle or lower-tier summary ids).
    pub source_ids: Vec<String>,
    /// In-game day (pass-injected, no wall clock).
    pub day: i64,
}

/// One soul record (D-4): the compression-exemption marker. The table
/// boundary IS the exemption — souls never enter summaries, so no tier
/// transition can decay them (§6.5:1291-95). `payload` is JSON-in-TEXT
/// with internal shape owned by T6/§8 — T3 stores it opaquely.
/// `char_id` is NOT gated against `characters` at T3 (T6 owns the
/// write-time gate, D-4).
#[derive(Clone, PartialEq, Debug)]
pub struct SoulRecord {
    /// The character the soul belongs to (PK).
    pub char_id: String,
    /// sha256 hex of the payload (change detection for T6/§8).
    pub content_hash: String,
    /// Opaque JSON payload (goals/voice/boundaries/…; T6-owned shape).
    pub payload: serde_json::Value,
    /// In-game day of the last update (pass-injected).
    pub updated_day: i64,
}
