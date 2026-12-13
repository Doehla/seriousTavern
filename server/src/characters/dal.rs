//! The characters DAL (§4.1): DDL, two-layer CRUD surface, read-side
//! tier composition, visibility-filtered secrets, and the two-pass
//! load-time dangling report. Free functions over `&Store`
//! (tombstone.rs style) — this module owns ALL character SQL; the store
//! layer only calls [`ensure_tables`] for lifecycle convergence.
//!
//! # Asset assignments (§4.5–§4.6, task 0007-T6)
//!
//! Avatar/portrait/voice assignments live ON the character record
//! (`avatar_ref`/`portrait_ref`/`voice_refs` columns) as bare content
//! hashes (64-char lowercase hex sha256) referencing files at the
//! shared asset root — no second storage mechanism for pixels/audio
//! (decision log 2026-12-12: "the store never holds binary blobs").
//! Refs are grammar-validated at every write path, never existence-
//! checked (DAL is pure SQL; the shared root lives in
//! `campaign/bootstrap`). They enter NO dangling report: grammar-valid
//! by construction, with no retirement semantics for assets (the
//! hash lifecycle is add-by-hash-never-update — enforced fs-side by
//! [`crate::campaign::bootstrap::write_content_file`], which keeps an
//! existing file as-is; store-side there is no UPDATE path for an
//! asset file at all). Reassignment of a character's fields is state
//! change, not asset mutation — allowed and expected (§4.5).

use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::CharacterError;
use super::types::{CharacterRecord, Provenance};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The `characters` table statement (task 0007-T2). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (rules/dal.rs precedent). One statement per entry — the public query
/// channel prepares a single statement per call.
pub(super) const CHARACTER_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS characters (
        id            TEXT PRIMARY KEY,
        label         TEXT NOT NULL,
        kind          TEXT NOT NULL,
        provenance    TEXT NOT NULL,
        archetype_ref TEXT,
        body          TEXT NOT NULL,
        location      TEXT,
        health        TEXT,
        status_flags  TEXT,
        stats         TEXT NOT NULL,
        avatar_ref    TEXT,
        portrait_ref  TEXT,
        voice_refs    TEXT NOT NULL DEFAULT '[]'
    )"];

/// Column list shared by every SELECT (row indices are positional).
/// The three asset columns (task 0007-T6) are appended LAST — matching
/// the DDL column order, which the positional row reader depends on.
const SELECT_COLUMNS: &str = "id, label, kind, provenance, archetype_ref, body, location, \
                              health, status_flags, stats, avatar_ref, portrait_ref, voice_refs";

/// The asset columns the migration step ([`ensure_asset_columns`]) adds
/// to pre-T6 `characters` tables: (column name, ALTER statement).
/// `voice_refs` carries `NOT NULL DEFAULT '[]'` so existing rows
/// backfill automatically; avatar/portrait backfill NULL (unassigned).
const ASSET_COLUMNS: [(&str, &str); 3] = [
    (
        "avatar_ref",
        "ALTER TABLE characters ADD COLUMN avatar_ref TEXT",
    ),
    (
        "portrait_ref",
        "ALTER TABLE characters ADD COLUMN portrait_ref TEXT",
    ),
    (
        "voice_refs",
        "ALTER TABLE characters ADD COLUMN voice_refs TEXT NOT NULL DEFAULT '[]'",
    ),
];

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, tombstone row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, CharacterError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            CharacterError::Store(crate::store::StoreError::Sql(format!(
                "character row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable refs/JSON columns; scope
/// `opt_text` precedent — present-but-not-text is a corrupt row).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, CharacterError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(CharacterError::Store(crate::store::StoreError::Sql(
            format!("character row column `{column}` is neither text nor null"),
        ))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`CharacterError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, CharacterError> {
    EntityId::parse(raw).map_err(|_| CharacterError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored JSON cell; unparseable = corrupt data (named
/// [`CharacterError::InvalidBody`] carrying the raw string).
fn parse_json(raw: &str) -> Result<serde_json::Value, CharacterError> {
    serde_json::from_str(raw).map_err(|_| CharacterError::InvalidBody {
        raw: raw.to_string(),
    })
}

/// Parse a stored provenance cell (named [`CharacterError::BadProvenance`]).
fn parse_provenance(raw: &str) -> Result<Provenance, CharacterError> {
    Provenance::parse(raw).ok_or_else(|| CharacterError::BadProvenance {
        raw: raw.to_string(),
    })
}

/// Parse a stored `status_flags` cell: a JSON array of strings (§4.1);
/// corrupt rows refuse with [`CharacterError::BadStatusFlags`].
fn parse_status_flags(raw: &str) -> Result<Vec<String>, CharacterError> {
    let value = parse_json(raw)?;
    let arr = value
        .as_array()
        .ok_or_else(|| CharacterError::BadStatusFlags {
            raw: raw.to_string(),
        })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(
            item.as_str()
                .ok_or_else(|| CharacterError::BadStatusFlags {
                    raw: raw.to_string(),
                })?
                .to_string(),
        );
    }
    Ok(out)
}

/// Parse a stored `voice_refs` cell: a JSON array of content-hash
/// strings (§4.6). Corrupt rows refuse LOUDLY (T2 row-helper
/// convention — never silently defaults): unparseable cells refuse as
/// [`CharacterError::InvalidBody`] (parse_json precedent, shared with
/// `parse_status_flags`), non-array / non-string / bad-hash elements
/// refuse as [`CharacterError::BadVoiceRefs`] via the same grammar
/// check the write gates enforce ([`validate_voice_refs`]).
fn parse_voice_refs(raw: &str) -> Result<Vec<String>, CharacterError> {
    let value = parse_json(raw)?;
    validate_voice_refs(&value)?;
    // `validate_voice_refs` proved the shape; the clone keeps the
    // parser total without a second unwrap path.
    let arr = value.as_array().expect("validated array");
    Ok(arr
        .iter()
        .map(|item| item.as_str().expect("validated string").to_string())
        .collect())
}

// --- write-time validation gates (§4.1 normative contracts) -------------------

/// Validate a `body` value at write time: must be a JSON object (§4.1
/// field groups ARE top-level JSON keys) and its optional `secrets`
/// entry must carry the §4.1/§1.6 shape — an array of
/// `{"text": string, "visibility": "gm"|"player"}` objects. Free-form
/// values inside the other field groups are not shape-checked (only
/// what §4.1 makes normative is validated).
fn validate_body(body: &serde_json::Value) -> Result<(), CharacterError> {
    if !body.is_object() {
        return Err(CharacterError::InvalidBody {
            raw: body.to_string(),
        });
    }
    let Some(secrets) = body.get("secrets") else {
        return Ok(());
    };
    let entries = secrets
        .as_array()
        .ok_or_else(|| CharacterError::InvalidSecrets {
            raw: secrets.to_string(),
        })?;
    for entry in entries {
        let obj = entry
            .as_object()
            .ok_or_else(|| CharacterError::InvalidSecrets {
                raw: entry.to_string(),
            })?;
        // `text` must be a string (§4.1 secret shape).
        if obj.get("text").and_then(|v| v.as_str()).is_none() {
            return Err(CharacterError::InvalidSecrets {
                raw: entry.to_string(),
            });
        }
        // `visibility` must parse (§1.6; named rejection).
        let raw = obj
            .get("visibility")
            .and_then(|v| v.as_str())
            .ok_or_else(|| CharacterError::InvalidSecrets {
                raw: entry.to_string(),
            })?;
        if Visibility::parse(raw).is_none() {
            return Err(CharacterError::BadVisibility {
                raw: raw.to_string(),
            });
        }
    }
    Ok(())
}

/// Validate a `stats` map at write time (§4.1 rule interlock): a JSON
/// object whose keys parse as `rule.tracker.*` ids (EntityId grammar +
/// domain/kind check) and whose values are JSON numbers. Empty object
/// when no rule module is selected (§4.1).
fn validate_stats(stats: &serde_json::Value) -> Result<(), CharacterError> {
    let obj = stats
        .as_object()
        .ok_or_else(|| CharacterError::BadStatKey {
            raw: stats.to_string(),
        })?;
    for (key, value) in obj {
        let stat_id =
            EntityId::parse(key).map_err(|_| CharacterError::BadStatKey { raw: key.clone() })?;
        if stat_id.domain() != "rule" || stat_id.kind() != "tracker" {
            return Err(CharacterError::BadStatKey { raw: key.clone() });
        }
        if !value.is_number() {
            return Err(CharacterError::BadStatValue {
                key: key.clone(),
                raw: value.to_string(),
            });
        }
    }
    Ok(())
}

/// Validate a `status_flags` value at write time (§4.1): a JSON array
/// of strings.
fn validate_status_flags(flags: &serde_json::Value) -> Result<(), CharacterError> {
    let arr = flags
        .as_array()
        .ok_or_else(|| CharacterError::BadStatusFlags {
            raw: flags.to_string(),
        })?;
    if arr.iter().all(|item| item.is_string()) {
        Ok(())
    } else {
        Err(CharacterError::BadStatusFlags {
            raw: flags.to_string(),
        })
    }
}

/// Asset-hash grammar (§4.5/§4.6): exactly 64 chars, all lowercase hex
/// (`[0-9a-f]`) — the sha256 content hash by which assets are keyed
/// (files are `<hash>.<ext>`; identity is the hash, extension-agnostic:
/// images and voice text share one scheme and the presentation layer
/// resolves `<hash>.*`).
///
/// # Why grammar-only validation, with NO asset index table (T6 D2)
///
/// The content-addressed scheme IS the asset index: files are
/// self-indexing (file name = sha256 of bytes), the store never holds
/// blobs (decision log 2026-12-12), and the codebase's registry-table
/// philosophy is explicit (architecture.md — stories enumerated via
/// `dolt_branches()`, "no registry table"). Assets are GLOBAL across
/// stories while store tables are per-branch state — a registry table
/// would be per-branch state about global files (cross-branch drift
/// hazard). No writer exists yet beyond bootstrap's FILE ingestion
/// (§8.1 image-gen is Phase 5+), so an index table now would be
/// speculative infrastructure with zero production writers. The
/// acceptance criterion asks for INVALID-hash rejection (grammar), not
/// unknown-hash rejection (existence). REVISIT TRIGGER: if a Phase 5+
/// writer (§8.1 generation, pack asset manifests) ever needs existence
/// tracking, add the insert-only index table THEN, with its writer.
///
/// Hash lifecycle: assets are added by hash, never updated in place —
/// enforced fs-side by `write_content_file` (existing file kept
/// as-is); store-side there is no UPDATE path for an asset file at
/// all. Reassignment of a character's fields is state change, not
/// asset mutation — allowed and expected (§4.5).
fn validate_asset_hash(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Write-time gate for an avatar/portrait assignment (§4.5): the raw
/// string must be a valid content hash ([`validate_asset_hash`]);
/// refusals are named ([`CharacterError::BadAssetRef`]) and name the
/// offending raw string verbatim.
fn validate_asset_ref(field: &str, raw: &str) -> Result<(), CharacterError> {
    if validate_asset_hash(raw) {
        Ok(())
    } else {
        Err(CharacterError::BadAssetRef {
            field: field.to_string(),
            raw: raw.to_string(),
        })
    }
}

/// Write-time gate for a `voice_refs` assignment (§4.6): must be a
/// JSON array whose every element is a string passing
/// [`validate_asset_hash`]. Refusal is named
/// ([`CharacterError::BadVoiceRefs`]) and names the first offending
/// element + its index (order preserved verbatim; duplicates allowed;
/// empty array = no samples).
fn validate_voice_refs(value: &serde_json::Value) -> Result<(), CharacterError> {
    let arr = value
        .as_array()
        .ok_or_else(|| CharacterError::BadVoiceRefs {
            raw: value.to_string(),
            index: None,
        })?;
    for (index, item) in arr.iter().enumerate() {
        let Some(raw) = item.as_str() else {
            return Err(CharacterError::BadVoiceRefs {
                raw: item.to_string(),
                index: Some(index),
            });
        };
        if !validate_asset_hash(raw) {
            return Err(CharacterError::BadVoiceRefs {
                raw: raw.to_string(),
                index: Some(index),
            });
        }
    }
    Ok(())
}

// --- lifecycle ------------------------------------------------------------------

/// Migration step (task 0007-T6 — the first ALTER migration in this
/// codebase; every table before it was born complete): add the asset
/// columns to pre-T6 `characters` tables. Idempotent PRAGMA guard —
/// `PRAGMA table_info(characters)` lists the existing columns and each
/// missing one gets its `ALTER TABLE … ADD COLUMN` (existing rows
/// backfill via the column defaults: NULL for avatar/portrait, `'[]'`
/// for voice_refs). A no-op on fresh DBs and on re-runs (ensure runs on
/// EVERY create/open — OQ-2 ruling B pattern). Module-owned here: the
/// characters module owns its table.
fn ensure_asset_columns(store: &Store) -> Result<(), CharacterError> {
    let mut existing: Vec<String> = Vec::new();
    for row in store.query("PRAGMA table_info(characters)", &[])? {
        existing.push(text(&row, 1, "name")?);
    }
    for (column, ddl) in ASSET_COLUMNS {
        if !existing.iter().any(|name| name == column) {
            store.query(ddl, &[])?;
        }
    }
    Ok(())
}

/// Idempotent convergence step: ensure the `characters` table exists so
/// stores created before task 0007-T2 converge on open without a
/// migration framework. Additive DDL only — existing tables untouched.
/// Also converges pre-T6 tables onto the asset columns
/// ([`ensure_asset_columns`]).
pub fn ensure_tables(store: &Store) -> Result<(), CharacterError> {
    for statement in CHARACTER_TABLE_DDL {
        store.query(statement, &[])?;
    }
    ensure_asset_columns(store)?;
    Ok(())
}

// --- existence + live-id helpers ------------------------------------------------

/// Character existence (create-time duplicate guard).
fn character_exists(store: &Store, id: &EntityId) -> Result<bool, CharacterError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Pass-1 id set for the two-pass report (§1.2; event `live_event_ids`
/// precedent): character ids ∪ scope-instance ids ∪ rule module/entry
/// ids. The live set spans every domain character refs point at, so
/// `archetype_ref` (`char.*`), `location` (`scope.*`), and stats keys
/// (`rule.tracker.*`) each resolve against their own domain's live rows
/// (event refs resolve against event ids ∪ scope instances the same
/// way). Duplicate ids are impossible (PKs) — `index_ids` would name one
/// as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, CharacterError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id(&text(&row, 0, "id")?)?);
    }
    for row in store.query(
        "SELECT instance_id FROM scope_instances ORDER BY instance_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "instance_id")?)?);
    }
    for row in store.query("SELECT module_id FROM rule_modules ORDER BY module_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "module_id")?)?);
    }
    for row in store.query("SELECT entry_id FROM rule_entries ORDER BY entry_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "entry_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Resolve the provenance of a character row, if present (archetype
/// gate input; `None` = no row).
fn character_provenance(
    store: &Store,
    id: &EntityId,
) -> Result<Option<Provenance>, CharacterError> {
    let rows = store.query(
        "SELECT provenance FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(parse_provenance(&text(row, 0, "provenance")?)?))
}

// --- create surface --------------------------------------------------------------

/// Create one character record (§4.1; ids assigned by the caller — this
/// module validates, never generates). Validation order (deterministic):
/// label non-empty (named [`CharacterError::EmptyLabel`] — label/body
/// PRESENCE is not a runtime step: the non-`Option` parameters +
/// `NOT NULL` DDL enforce it) → id domain (`char.*`) → kind grammar +
/// id-kind agreement (rules `check_entry_id` precedent: the kind IS the
/// id's kind segment) → duplicate guard → `archetype_ref` gate (must
/// resolve to a LIVE character row with provenance `baseline`; named
/// refusal otherwise) → `body.secrets` visibility gate → `stats` key/
/// value gate → asset gates (§4.5/§4.6: avatar/portrait hash grammar,
/// voice_refs array grammar — appended LAST, T6) → INSERT. Baseline
/// rows are immutable content from here on (D4 guard on every update
/// path).
///
/// Asset params (T6): `avatar_ref`/`portrait_ref` are optional content
/// hashes (bare 64-char lowercase hex; `None` = unassigned → NULL);
/// `voice_refs` is an optional JSON array of content hashes (`None`
/// stores `[]`). All three are assignment state on the record — the
/// asset files themselves live at the shared asset root, hash-keyed.
#[allow(clippy::too_many_arguments)]
pub fn create_character(
    store: &Store,
    id: &EntityId,
    kind: &str,
    provenance: Provenance,
    archetype_ref: Option<&EntityId>,
    label: &str,
    body: &serde_json::Value,
    stats: &serde_json::Value,
    avatar_ref: Option<&str>,
    portrait_ref: Option<&str>,
    voice_refs: Option<&serde_json::Value>,
) -> Result<(), CharacterError> {
    // Empty-label guard FIRST (§4.1: every record carries a human-
    // readable label; presence is type/DDL-enforced, non-emptiness is
    // runtime-enforced with a named refusal).
    if label.is_empty() {
        return Err(CharacterError::EmptyLabel {
            id: id.as_str().to_string(),
        });
    }
    if id.domain() != "char" {
        return Err(CharacterError::BadDomain {
            raw: id.as_str().to_string(),
        });
    }
    if !crate::ids::is_word_segment(kind) || kind != id.kind() {
        return Err(CharacterError::BadKind {
            raw: kind.to_string(),
        });
    }
    if character_exists(store, id)? {
        return Err(CharacterError::DuplicateCharacter {
            id: id.as_str().to_string(),
        });
    }
    if let Some(ref_id) = archetype_ref {
        // Archetype gate (§4.1): must resolve to a LIVE row whose
        // provenance is `baseline`. Unknown id AND non-baseline row both
        // refuse here; the named variants distinguish them (campaign
        // records reference BASELINE archetypes).
        match character_provenance(store, ref_id)? {
            Some(Provenance::Baseline) => {}
            Some(_) => {
                return Err(CharacterError::NonBaselineArchetype {
                    id: id.as_str().to_string(),
                    archetype_ref: ref_id.as_str().to_string(),
                });
            }
            None => {
                return Err(CharacterError::UnknownArchetype {
                    id: id.as_str().to_string(),
                    archetype_ref: ref_id.as_str().to_string(),
                });
            }
        }
    }
    validate_body(body)?;
    validate_stats(stats)?;
    // Asset gates (T6 §4.5/§4.6) — appended AFTER the existing last
    // gate (stats) and BEFORE the INSERT: deterministic named-refusal
    // ordering (pinned in tests/characters.rs). Grammar-only by
    // design — see [`validate_asset_hash`]'s D2 rationale.
    if let Some(raw) = avatar_ref {
        validate_asset_ref("avatar", raw)?;
    }
    if let Some(raw) = portrait_ref {
        validate_asset_ref("portrait", raw)?;
    }
    if let Some(voice) = voice_refs {
        validate_voice_refs(voice)?;
    }
    store.query(
        "INSERT INTO characters \
         (id, label, kind, provenance, archetype_ref, body, location, \
          health, status_flags, stats, avatar_ref, portrait_ref, voice_refs) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(label.to_string()),
            Value::Text(kind.to_string()),
            Value::Text(provenance.as_str().to_string()),
            archetype_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(body.to_string()),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Text(stats.to_string()),
            avatar_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
            portrait_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
            // None → store the empty array (§4.6: empty = no samples).
            Value::Text(
                voice_refs
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "[]".to_string()),
            ),
        ],
    )?;
    Ok(())
}

// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse a `characters` row (column order fixed by [`SELECT_COLUMNS`]).
/// The RAW stored row — tier composition (D1) happens on the read
/// surface, never here.
fn parse_character_row(row: Row) -> Result<CharacterRecord, CharacterError> {
    Ok(CharacterRecord {
        id: parse_id(&text(&row, 0, "id")?)?,
        label: text(&row, 1, "label")?,
        kind: text(&row, 2, "kind")?,
        provenance: parse_provenance(&text(&row, 3, "provenance")?)?,
        archetype_ref: match opt_text(&row, 4, "archetype_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        body: parse_json(&text(&row, 5, "body")?)?,
        location: match opt_text(&row, 6, "location")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        health: match opt_text(&row, 7, "health")? {
            Some(raw) => Some(parse_json(&raw)?),
            None => None,
        },
        status_flags: match opt_text(&row, 8, "status_flags")? {
            Some(raw) => Some(parse_status_flags(&raw)?),
            None => None,
        },
        stats: parse_json(&text(&row, 9, "stats")?)?,
        // Asset assignments (§4.5/§4.6; T6) — appended LAST in
        // SELECT_COLUMNS (positional-index safety). avatar/portrait
        // are bare hash strings (NULL = unassigned); voice_refs is a
        // JSON array of hashes (strict parse — corrupt rows refuse
        // loudly, never silently default).
        avatar_ref: opt_text(&row, 10, "avatar_ref")?,
        portrait_ref: opt_text(&row, 11, "portrait_ref")?,
        voice_refs: match opt_text(&row, 12, "voice_refs")? {
            Some(raw) => parse_voice_refs(&raw)?,
            None => Vec::new(),
        },
    })
}

// --- read-side tier composition (§4.1 layering) -----------------------------------

/// Compose a campaign body with its baseline archetype's body: shallow
/// merge at the top-level JSON key (field-group) level — archetype
/// groups first, campaign-stored keys override — except `secrets`,
/// which CONCATENATES archetype-then-campaign (§4.1: each secret
/// carries its own visibility tag; both tiers' secrets surface).
/// Both bodies are JSON objects by the create gate; the defensive
/// fallbacks keep a corrupt row from panicking.
fn compose_bodies(
    archetype_body: &serde_json::Value,
    campaign_body: &serde_json::Value,
) -> serde_json::Value {
    let Some(arch) = archetype_body.as_object() else {
        return campaign_body.clone();
    };
    let Some(camp) = campaign_body.as_object() else {
        return archetype_body.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in arch {
        out.insert(key.clone(), value.clone());
    }
    for (key, value) in camp {
        out.insert(key.clone(), value.clone());
    }
    // Secrets concatenate archetype-then-campaign (override loop above
    // may have stored the campaign list; the concat replaces it).
    let mut secrets = Vec::new();
    if let Some(list) = arch.get("secrets").and_then(|v| v.as_array()) {
        secrets.extend(list.iter().cloned());
    }
    if let Some(list) = camp.get("secrets").and_then(|v| v.as_array()) {
        secrets.extend(list.iter().cloned());
    }
    if !secrets.is_empty() {
        out.insert("secrets".to_string(), serde_json::Value::Array(secrets));
    }
    serde_json::Value::Object(out)
}

/// Filter a composed body's `secrets` to the audience (§1.6): keeps
/// entries whose tag is at least as public as the audience
/// ([`Visibility::visible_to_audience`]). GM audience (or `None` = GM
/// view) sees everything; player audience sees player-tagged entries.
/// The layer FILTERS derived state — stored secrets are never deleted
/// (§1.1 nothing-secret-by-omission).
fn filter_secrets(body: &mut serde_json::Value, audience: Visibility) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let Some(list) = obj.get("secrets").and_then(|v| v.as_array()) else {
        return;
    };
    let kept: Vec<serde_json::Value> = list
        .iter()
        .filter(|entry| {
            entry
                .get("visibility")
                .and_then(|v| v.as_str())
                .and_then(Visibility::parse)
                .is_some_and(|tag| tag.visible_to_audience(audience))
        })
        .cloned()
        .collect();
    obj.insert("secrets".to_string(), serde_json::Value::Array(kept));
}

/// Fetch one raw row by id (composition input; `None` = absent).
fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<CharacterRecord>, CharacterError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM characters WHERE id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_character_row).transpose()
}

/// Compose + filter one raw record for the read surface (§4.1/D1):
/// when `archetype_ref` resolves, the body composes with the archetype
/// (a dangling ref is a NAMED error on read — the two-pass
/// [`dangling_report`] covers the report side); then secrets filter by
/// audience (`None` = GM view, no filtering).
fn compose_and_filter(
    store: &Store,
    mut record: CharacterRecord,
    audience: Option<Visibility>,
) -> Result<CharacterRecord, CharacterError> {
    if let Some(ref_id) = record.archetype_ref.clone() {
        match fetch_raw(store, &ref_id)? {
            Some(archetype) => {
                record.body = compose_bodies(&archetype.body, &record.body);
            }
            None => {
                return Err(CharacterError::UnknownArchetype {
                    id: record.id.as_str().to_string(),
                    archetype_ref: ref_id.as_str().to_string(),
                });
            }
        }
    }
    if let Some(audience) = audience {
        filter_secrets(&mut record.body, audience);
    }
    Ok(record)
}

// --- read surface ----------------------------------------------------------------

/// Fetch one character by id (§4.1). `audience` `None` = GM view (no
/// filtering); `Some(v)` filters secrets to entries visible to that
/// audience ([`Visibility::visible_to_audience`]). Tier composition per
/// D1 when `archetype_ref` resolves — a dangling ref is a NAMED error
/// ([`CharacterError::UnknownArchetype`]; the two-pass
/// [`dangling_report`] covers the report side). Absent id = `Ok(None)`.
pub fn get_character(
    store: &Store,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<CharacterRecord>, CharacterError> {
    fetch_raw(store, id)?
        .map(|record| compose_and_filter(store, record, audience))
        .transpose()
}

/// List character records ordered by id (deterministic, §4.1), optional
/// provenance filter, with visibility-filtered secrets per `audience`
/// (`None` = GM view). Same composition + named-dangling semantics as
/// [`get_character`].
pub fn list_characters(
    store: &Store,
    provenance: Option<Provenance>,
    audience: Option<Visibility>,
) -> Result<Vec<CharacterRecord>, CharacterError> {
    let (sql, params): (String, Vec<Value>) = match provenance {
        Some(p) => (
            format!("SELECT {SELECT_COLUMNS} FROM characters WHERE provenance = ? ORDER BY id"),
            vec![Value::Text(p.as_str().to_string())],
        ),
        None => (
            format!("SELECT {SELECT_COLUMNS} FROM characters ORDER BY id"),
            Vec::new(),
        ),
    };
    let mut out = Vec::new();
    for row in store.query(&sql, &params)? {
        let record = parse_character_row(row)?;
        out.push(compose_and_filter(store, record, audience)?);
    }
    Ok(out)
}

// --- update surface (campaign rows only; D4 immutability guard) -------------------

/// Fetch the RAW row and apply the D4 immutability guard: baseline rows
/// refuse every update path with [`CharacterError::ImmutableBaseline`]
/// (message names the id); absent rows refuse with
/// [`CharacterError::UnknownCharacter`]. Returns the raw (uncomposed,
/// unfiltered) record for the write paths.
fn fetch_mutable(store: &Store, id: &EntityId) -> Result<CharacterRecord, CharacterError> {
    let record = fetch_raw(store, id)?.ok_or_else(|| CharacterError::UnknownCharacter {
        id: id.as_str().to_string(),
    })?;
    if record.provenance == Provenance::Baseline {
        return Err(CharacterError::ImmutableBaseline {
            id: id.as_str().to_string(),
        });
    }
    Ok(record)
}

/// Update mutable state fields (§4.1) — campaign rows only (D4). Patch
/// semantics: each parameter `None` leaves that column UNCHANGED;
/// `Some` replaces it. `location` must resolve to a live scope instance
/// (§3.3 anchoring; named [`CharacterError::UnknownLocation`] otherwise);
/// `status_flags` must be a JSON array of strings.
pub fn update_state(
    store: &Store,
    id: &EntityId,
    location: Option<&EntityId>,
    health: Option<&serde_json::Value>,
    status_flags: Option<&serde_json::Value>,
) -> Result<(), CharacterError> {
    fetch_mutable(store, id)?;
    if let Some(loc) = location
        && store.get_scope_instance(loc.as_str())?.is_none()
    {
        return Err(CharacterError::UnknownLocation {
            id: id.as_str().to_string(),
            location: loc.as_str().to_string(),
        });
    }
    if let Some(flags) = status_flags {
        validate_status_flags(flags)?;
    }
    // One UPDATE per present field (single-statement query channel;
    // COALESCE-style patch via explicit column sets).
    if let Some(loc) = location {
        store.query(
            "UPDATE characters SET location = ? WHERE id = ?",
            &[
                Value::Text(loc.as_str().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(health) = health {
        store.query(
            "UPDATE characters SET health = ? WHERE id = ?",
            &[
                Value::Text(health.to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(flags) = status_flags {
        store.query(
            "UPDATE characters SET status_flags = ? WHERE id = ?",
            &[
                Value::Text(flags.to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    Ok(())
}

/// Replace the `stats` map (§4.1) — campaign rows only (D4). Key gates
/// identical to create: keys parse as `rule.tracker.*` ids, values JSON
/// numbers ([`validate_stats`]).
pub fn update_stats(
    store: &Store,
    id: &EntityId,
    stats: &serde_json::Value,
) -> Result<(), CharacterError> {
    fetch_mutable(store, id)?;
    validate_stats(stats)?;
    store.query(
        "UPDATE characters SET stats = ? WHERE id = ?",
        &[
            Value::Text(stats.to_string()),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Shallow top-level-key patch of `body` (§4.1 field groups) — campaign
/// rows only (D4). Keys in `patches` override the stored body's
/// top-level keys; other keys survive untouched. `secrets` patches
/// re-validate the §4.1/§1.6 shape (the merged body passes
/// [`validate_body`], so an invalid visibility string refuses here too).
pub fn update_body_fields(
    store: &Store,
    id: &EntityId,
    patches: &serde_json::Value,
) -> Result<(), CharacterError> {
    let record = fetch_mutable(store, id)?;
    let patch_obj = patches
        .as_object()
        .ok_or_else(|| CharacterError::InvalidBody {
            raw: patches.to_string(),
        })?;
    let mut merged = match record.body.as_object() {
        Some(obj) => obj.clone(),
        None => serde_json::Map::new(),
    };
    for (key, value) in patch_obj {
        merged.insert(key.clone(), value.clone());
    }
    let merged = serde_json::Value::Object(merged);
    validate_body(&merged)?;
    store.query(
        "UPDATE characters SET body = ? WHERE id = ?",
        &[
            Value::Text(merged.to_string()),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Update the three asset assignments (§4.5/§4.6, T6 field-group
/// update — T2 pattern) — campaign rows only (D4: baseline rows'
/// packaged assignments are frozen, `fetch_mutable` refuses them).
/// Patch semantics: each parameter `None` leaves that column
/// UNCHANGED; `Some` replaces it wholesale. Grammar gates run on ALL
/// present fields BEFORE any UPDATE (write atomicity: a bad voice_refs
/// in the same call as a good avatar leaves the avatar untouched).
///
/// KNOWN LIMITATION (mirrors T2 `update_state`): CLEARING an
/// assignment is NOT supported — `Option` parameters cannot NULL a
/// column, and no sentinel is invented. Revisit only if a consumer
/// needs unassign.
pub fn update_assets(
    store: &Store,
    id: &EntityId,
    avatar: Option<&str>,
    portrait: Option<&str>,
    voice: Option<&serde_json::Value>,
) -> Result<(), CharacterError> {
    fetch_mutable(store, id)?;
    if let Some(raw) = avatar {
        validate_asset_ref("avatar", raw)?;
    }
    if let Some(raw) = portrait {
        validate_asset_ref("portrait", raw)?;
    }
    if let Some(value) = voice {
        validate_voice_refs(value)?;
    }
    // One UPDATE per present field (single-statement query channel;
    // COALESCE-style patch via explicit column sets — update_state
    // precedent).
    if let Some(raw) = avatar {
        store.query(
            "UPDATE characters SET avatar_ref = ? WHERE id = ?",
            &[
                Value::Text(raw.to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(raw) = portrait {
        store.query(
            "UPDATE characters SET portrait_ref = ? WHERE id = ?",
            &[
                Value::Text(raw.to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(value) = voice {
        store.query(
            "UPDATE characters SET voice_refs = ? WHERE id = ?",
            &[
                Value::Text(value.to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    Ok(())
}

// --- retirement (§1.8/§4.2) --------------------------------------------------------

/// Retire a character: DELETE the row + [`tombstone::add`] so later
/// refs classify Retired, never Missing (§1.8/§4.2 pattern — the event
/// `delete_event` precedent; the brief's "retirement, not deletion"
/// names the SEMANTICS: tombstoned retirement reports as `retired`,
/// unlike a silent delete which would report `missing`). Works on
/// baseline AND campaign rows (D4: one of the two baseline-lifecycle
/// ops; `create_character` is the other). Unknown id refuses with
/// [`CharacterError::UnknownCharacter`] and mints NO tombstone —
/// otherwise a ref to a never-existent id would misclassify Retired
/// instead of Missing (§1.2).
pub fn retire_character(store: &Store, id: &EntityId, reason: &str) -> Result<(), CharacterError> {
    if !character_exists(store, id)? {
        return Err(CharacterError::UnknownCharacter {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => CharacterError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => CharacterError::Id(e),
    })?;
    Ok(())
}

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live set + pass-2 report (rules/dangling_report + event
/// dangling_report precedents): for every character row, refs =
/// `archetype_ref` (`char.*`) + `location` (`scope.*`) + stats keys
/// (`rule.tracker.*`); resolved against the union live id set (chars ∪
/// scope instances ∪ rule modules/entries) and the tombstone index —
/// retired ≠ missing ([`crate::ids::find_dangling`]).
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, CharacterError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT archetype_ref, location, stats FROM characters ORDER BY id",
        &[],
    )? {
        if let Some(raw) = opt_text(&row, 0, "archetype_ref")? {
            refs.push(parse_id(&raw)?);
        }
        if let Some(raw) = opt_text(&row, 1, "location")? {
            refs.push(parse_id(&raw)?);
        }
        let stats = parse_json(&text(&row, 2, "stats")?)?;
        if let Some(obj) = stats.as_object() {
            for key in obj.keys() {
                refs.push(parse_id(key)?);
            }
        }
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => CharacterError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => CharacterError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
