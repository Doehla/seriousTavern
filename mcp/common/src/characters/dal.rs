//! The characters DAL (§4.1): DDL, two-layer CRUD surface, read-side
//! tier composition, visibility-filtered secrets, and the two-pass
//! load-time dangling report. Free functions over `&ReadOnlyStore`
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

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::CharacterError;
use super::types::{CharacterRecord, Provenance};

/// Column list shared by every SELECT (row indices are positional).
/// The three asset columns (task 0007-T6) are appended LAST — matching
/// the DDL column order, which the positional row reader depends on.
const SELECT_COLUMNS: &str = "id, label, kind, provenance, archetype_ref, body, location, \
                              health, status_flags, stats, avatar_ref, portrait_ref, voice_refs";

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

/// A valid content hash: 64 lowercase hex characters (§4.6 asset refs).
/// Pure grammar check (no DB); shared by the voice-refs row parser, which
/// enforces the same grammar the write gates enforce.
fn validate_asset_hash(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Shape check for a `voice_refs` assignment (§4.6): must be a JSON
/// array whose every element is a string passing [`validate_asset_hash`].
/// Refusal is named ([`CharacterError::BadVoiceRefs`]) and names the
/// first offending element + its index (order preserved verbatim;
/// duplicates allowed; empty array = no samples). On the read path this
/// is the row-parser grammar check (the write-side gate lives with the
/// harness).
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
fn fetch_raw(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<CharacterRecord>, CharacterError> {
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
    store: &ReadOnlyStore,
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
    store: &ReadOnlyStore,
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
    store: &ReadOnlyStore,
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
