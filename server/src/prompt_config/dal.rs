//! The prompt-config DAL (§6.2, task 0009-T2): DDL + override CRUD over
//! `&Store` (threads/dal.rs precedent — free fns, JSON-in-TEXT columns,
//! positional SELECT cells). Table `prompt_configs`, PK
//! `(config_name, role)`; one row per role under a config name (T2
//! ruling A3). The stored payload is the full [`PromptTemplate`] JSON
//! (strict: `deny_unknown_fields`); `role`/`config_name` columns are the
//! lookup keys and must agree with the payload on load.

use doltlite::{Row, Value};

use crate::llm::config::LlmConfig;
use crate::prompt_config::{PromptTemplate, validate_template};
use crate::store::Store;

use super::PromptConfigError;

// --- DDL (additive only; idempotent, store-lifecycle convergence) ----------------

/// The `prompt_configs` table statement (§6.2). One statement per entry
/// — the public query channel prepares a single statement per call.
pub(super) const PROMPT_CONFIGS_TABLE_DDL: [&str; 1] = [
    "CREATE TABLE IF NOT EXISTS prompt_configs (config_name TEXT NOT NULL, role TEXT NOT NULL, template TEXT NOT NULL, PRIMARY KEY (config_name, role))",
];

/// Ensure the `prompt_configs` table exists (store lifecycle convergence;
/// also re-run by [`super::materialize_defaults`] per the
/// story_materialize.rs idempotent-DDL precedent).
pub fn ensure_tables(store: &Store) -> Result<(), PromptConfigError> {
    for statement in PROMPT_CONFIGS_TABLE_DDL {
        store
            .query(statement, &[])
            .map_err(PromptConfigError::Store)?;
    }
    Ok(())
}

// --- row helpers (strict; corrupt rows are named failures) ------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — named
/// [`PromptConfigError::Invalid`], the row-level floor case [`super::
/// resolve`] falls back on; [`PromptConfigError::Store`] stays reserved
/// for genuine query failures).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, PromptConfigError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            PromptConfigError::Invalid(format!("prompt_configs row missing `{column}` cell"))
        })
}

/// Serialize a template to its stored JSON (strict shape ⇒ no failure
/// path in practice; named if it ever appears).
fn to_json(tpl: &PromptTemplate) -> Result<String, PromptConfigError> {
    serde_json::to_string(tpl)
        .map_err(|e| PromptConfigError::Invalid(format!("prompt config serialization failed: {e}")))
}

// --- CRUD ---------------------------------------------------------------------------

/// Load the override row for `(config_name, role)`: `None` when absent,
/// `Err` on a corrupt/payload-inconsistent row (strict — [`super::resolve`]
/// is the lenient floor wrapper). Unknown role text in the key column is
/// [`PromptConfigError::UnknownRole`].
pub fn get_override(
    store: &Store,
    config_name: &str,
    role: crate::llm::config::Role,
) -> Result<Option<PromptTemplate>, PromptConfigError> {
    let rows = store
        .query(
            "SELECT role, template FROM prompt_configs WHERE config_name = ? AND role = ?",
            &[
                Value::Text(config_name.to_string()),
                Value::Text(role.key()),
            ],
        )
        .map_err(PromptConfigError::Store)?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    // The role column is a PK part, so enum callers always match — but
    // direct SQL could plant anything: parse strictly, name the failure.
    let role_key = text(row, 0, "role")?;
    let parsed_role = super::role_from_key(&role_key)?;
    let json = text(row, 1, "template")?;
    let tpl: PromptTemplate = serde_json::from_str(&json)
        .map_err(|e| PromptConfigError::Invalid(format!("corrupt prompt config row: {e}")))?;
    if tpl.role != parsed_role || tpl.config_name != config_name {
        return Err(PromptConfigError::Invalid(format!(
            "prompt config row `{config_name}`/`{role_key}` disagrees with its payload"
        )));
    }
    Ok(Some(tpl))
}

/// Guarded in-place override write (§6.2 tuning; D-3/D-5): validate
/// (budget ceiling, slot whitelist, profile-exists when `llm` is
/// supplied), then UPSERT the `(config_name, role)` row — edits replace,
/// nothing retained (single-version model, no history table).
pub fn set_override(
    store: &Store,
    config_name: &str,
    template: &PromptTemplate,
    llm: Option<&LlmConfig>,
) -> Result<(), PromptConfigError> {
    ensure_tables(store)?;
    if template.config_name != config_name {
        return Err(PromptConfigError::Invalid(format!(
            "template config_name `{}` disagrees with key `{config_name}`",
            template.config_name
        )));
    }
    validate_template(template, llm)?;
    let json = to_json(template)?;
    store
        .query(
            "INSERT OR REPLACE INTO prompt_configs (config_name, role, template) VALUES (?, ?, ?)",
            &[
                Value::Text(config_name.to_string()),
                Value::Text(template.role.key()),
                Value::Text(json),
            ],
        )
        .map_err(PromptConfigError::Store)?;
    Ok(())
}

/// Plain default-row insert for [`super::materialize_defaults`] (D-4):
/// creation runs once per story (identity = branch), so no UPSERT — a
/// PK clash here is a real bug and surfaces as a store error.
pub(super) fn insert_default_row(
    store: &Store,
    tpl: &PromptTemplate,
) -> Result<(), PromptConfigError> {
    let json = to_json(tpl)?;
    store
        .query(
            "INSERT INTO prompt_configs (config_name, role, template) VALUES (?, ?, ?)",
            &[
                Value::Text(tpl.config_name.clone()),
                Value::Text(tpl.role.key()),
                Value::Text(json),
            ],
        )
        .map_err(PromptConfigError::Store)?;
    Ok(())
}
