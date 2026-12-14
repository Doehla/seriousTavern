//! Runtime-memory store tables (§6.3, task 0009-T3): the retrievable-
//! unit embedding table, the salience side table, the summary tier
//! records, and the soul-record exemption markers.
//!
//! # Model
//!
//! * `unit_embeddings` — one row per retrievable unit `(unit_kind,
//!   unit_id)`: content hash (backfill idempotency key, non-unique
//!   index — distinct units may share content), the dim, and the vector
//!   as a JSON array of f32 in TEXT (D-1: f32 round-trips exactly;
//!   BLOB rejected — the write channel carries JSON scalars only, D-7).
//!   `unit_kind` is a CLOSED discriminator ([`UnitKind`]): `lore` +
//!   `summary` ship, `chat` reserved (D1 deferral). First write pins
//!   the dim per store; a later mismatch is [`MemoryError::DimMismatch`].
//! * `unit_salience` — SIDE TABLE (recorded deviation from §6.4:1241
//!   "column on the record", ruling A2): records span incompatible
//!   shapes and salience is a MUTABLE derived score (recency decay);
//!   ALTERing existing tables breaks additive-only. Recomputable from
//!   chronicle (AC5); `scored_day` is pass-injected (no wall clock, D4).
//! * `summaries` — tier records 1–3 (per-turn / scene-arc digest /
//!   distilled per-scope snapshot; tier 0 = chronicle, no rows).
//!   `summary_id` derived `{pass_id}#{step_seq}` (chronicle record-id
//!   pattern — no new ID domain, A3). `source_ids` JSON-array
//!   provenance keeps drill-down to tier 0 always possible (AC6).
//! * `soul_records` — the table boundary IS the compression-exemption
//!   marker (§6.5): souls never enter summaries, so no tier transition
//!   can decay them. Payload is JSON-in-TEXT; internal shape owned by
//!   T6/§8 — T3 stores it opaquely.
//!
//! # vec1 ruling (D-5) + write path (D-7)
//!
//! No vec index (doltlite is SQLite-compatible; all indexes are
//! B-trees): similarity = pure-Rust [`cosine_similarity`] over
//! hot-window rows loaded via SQL (flat scan fine <~512 vectors).
//! "Versioned with data" is free: same-file tables ride dolt_add +
//! dolt_commit at the barrier; rewind restores embeddings in sync.
//! Writes are INSERT/DELETE only (updates = delete+insert, OQ-5); the
//! f32 vector is serialized to TEXT before entering the row.
//!
//! # Lifecycle (D-6)
//!
//! [`ensure_tables`] converges the four tables into the create/open
//! chains — additive `CREATE TABLE IF NOT EXISTS`, no schema-version
//! bump (OQ-2 ruling B; lore pattern verbatim). schema_version stays
//! '1'; the MIGRATIONS registry stays empty. T3 tables are NOT added
//! to checkpoint content_hashes (chronicle-only — derived/
//! recomputable, ruling A4).

mod cosine;
mod dal;
mod error;
mod types;

pub use cosine::cosine_similarity;
pub use dal::{
    create_summary, embedding_unchanged, ensure_tables, get_embedding, get_salience, get_soul,
    get_summaries, list_embeddings, list_salience_at_least, list_summaries, put_embedding,
    set_salience, summary_sources, upsert_soul,
};
pub use error::MemoryError;
pub use types::{Embedding, Salience, SoulRecord, SummaryRecord, UnitKind};
