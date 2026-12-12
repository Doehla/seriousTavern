//! T7: schema migrations (§1.8) — an append-only, single-step chain.
//!
//! Mechanism only: the production registry [`MIGRATIONS`] is empty until a
//! real schema change ships (T7 OQ-2). [`run`] is an explicit call, never
//! auto-on-open (OQ-1); [`SUPPORTED_SCHEMA_VERSION`] is the open-refusal
//! threshold (OQ-3). Deterministic: pure fn pointers, no wall-clock.

use std::collections::BTreeSet;
use std::fmt;

use crate::store::{Store, StoreError};

/// One single-step link in the migration chain. `to == from + 1`, enforced
/// by [`validate_registry`]; retired version ids are never reused (§1.2).
pub struct Migration {
    /// Version this step upgrades FROM.
    pub from: u32,
    /// Version this step upgrades TO (must be `from + 1`).
    pub to: u32,
    /// Stable step name (never reused, even if the step is retired).
    pub name: &'static str,
    /// The step's change: DDL first, manifest UPDATE after (OQ-6). A failed
    /// UPDATE leaves the version stale, but `IF NOT EXISTS` DDL is re-run
    /// safe, so re-running [`run`] converges.
    pub up: fn(&Store) -> Result<(), StoreError>,
}

/// Production registry: append-only; empty at T7 (OQ-2: mechanism only).
pub static MIGRATIONS: &[Migration] = &[];

/// Highest schema version this build can open; `Store::open` refuses stores
/// above it with a named reason (OQ-3). Equal to the chain max, else 1.
/// [`registry_selfcheck`] pins the invariant (test-only).
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Migration-pass failure: a step's `up` (or its manifest UPDATE) failed,
/// or the registry itself is invalid.
#[derive(Debug)]
pub enum MigrationError {
    /// A step failed; `step` is the step's `name` (or a phase label).
    Step {
        step: &'static str,
        source: StoreError,
    },
    /// The registry is invalid (gap, overlap, reuse, non-single-step).
    Registry(String),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrationError::Step { step, source } => {
                write!(f, "migration step `{step}` failed: {source}")
            }
            MigrationError::Registry(msg) => write!(f, "invalid migration registry: {msg}"),
        }
    }
}

impl std::error::Error for MigrationError {}

/// Registry invariants (§1.8): monotonic, single-step, contiguous, no id
/// reuse or overlap. The chain must start at 1 and each step's `from` must
/// equal the previous step's `to`.
pub fn validate_registry(chain: &[Migration]) -> Result<(), String> {
    let mut expected = 1u32;
    let mut seen: BTreeSet<&'static str> = BTreeSet::new();
    for m in chain {
        if m.to != m.from + 1 {
            return Err(format!(
                "migration `{}` is not single-step ({}→{})",
                m.name, m.from, m.to
            ));
        }
        if m.from != expected {
            return Err(format!(
                "migration `{}` starts at {} but the chain expects {} \
                 (gap, overlap, or id reuse)",
                m.name, m.from, expected
            ));
        }
        if !seen.insert(m.name) {
            return Err(format!("migration name `{}` is reused", m.name));
        }
        expected = m.to;
    }
    Ok(())
}

/// Read the manifest `schema_version` row via the SQL escape hatch (same
/// pattern as campaign.rs manifest access; the store keeps it private).
fn read_version(store: &Store) -> Result<u32, MigrationError> {
    let rows = store
        .query(
            "SELECT value FROM manifest WHERE key = 'schema_version'",
            &[],
        )
        .map_err(|e| MigrationError::Step {
            step: "read schema_version",
            source: e,
        })?;
    let text = rows
        .first()
        .and_then(|row| row.get(0))
        .and_then(|v| v.as_str())
        .ok_or_else(|| MigrationError::Step {
            step: "read schema_version",
            source: StoreError::Sql("schema_version row missing".into()),
        })?;
    text.parse::<u32>().map_err(|e| MigrationError::Step {
        step: "read schema_version",
        source: StoreError::Sql(format!("schema_version `{text}` not a u32: {e}")),
    })
}

/// Write the manifest `schema_version` row (idempotent replace).
fn write_version(store: &Store, version: u32) -> Result<(), StoreError> {
    store
        .query(
            "INSERT OR REPLACE INTO manifest (key, value) VALUES ('schema_version', ?)",
            &[doltlite::Value::Text(version.to_string())],
        )
        .map(|_| ())
}

/// Apply chain steps from the store's current version until the latest
/// reachable step, then return the final version (explicit call, OQ-1).
/// Steps run `up` first, manifest UPDATE after (OQ-6: failed UPDATE leaves
/// the version stale; `IF NOT EXISTS` DDL makes re-runs converge).
pub fn run(store: &Store, chain: &[Migration]) -> Result<u32, MigrationError> {
    validate_registry(chain).map_err(MigrationError::Registry)?;
    let mut version = read_version(store)?;
    while let Some(step) = chain.iter().find(|m| m.from == version) {
        (step.up)(store).map_err(|e| MigrationError::Step {
            step: step.name,
            source: e,
        })?;
        write_version(store, step.to).map_err(|e| MigrationError::Step {
            step: step.name,
            source: e,
        })?;
        version = step.to;
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_store: &Store) -> Result<(), StoreError> {
        Ok(())
    }

    /// Pins the OQ-3 invariant: SUPPORTED_SCHEMA_VERSION == chain max,
    /// else 1, and the production registry itself validates.
    #[test]
    fn registry_selfcheck() {
        validate_registry(MIGRATIONS).expect("prod registry must be valid");
        let max = MIGRATIONS.iter().map(|m| m.to).max().unwrap_or(1);
        assert_eq!(SUPPORTED_SCHEMA_VERSION, max);
    }

    #[test]
    fn validate_registry_accepts_contiguous_chain() {
        let chain = [
            Migration {
                from: 1,
                to: 2,
                name: "a",
                up: noop,
            },
            Migration {
                from: 2,
                to: 3,
                name: "b",
                up: noop,
            },
        ];
        assert!(validate_registry(&chain).is_ok());
        assert!(validate_registry(&[]).is_ok());
    }

    #[test]
    fn validate_registry_rejects_bad_chains() {
        // Non-single-step.
        let bad = [Migration {
            from: 1,
            to: 3,
            name: "jump",
            up: noop,
        }];
        assert!(validate_registry(&bad).is_err());
        // Gap (3→4 after 1→2).
        let gap = [
            Migration {
                from: 1,
                to: 2,
                name: "a",
                up: noop,
            },
            Migration {
                from: 3,
                to: 4,
                name: "b",
                up: noop,
            },
        ];
        assert!(validate_registry(&gap).is_err());
        // Duplicate from-version (overlap).
        let overlap = [
            Migration {
                from: 1,
                to: 2,
                name: "a",
                up: noop,
            },
            Migration {
                from: 1,
                to: 2,
                name: "a2",
                up: noop,
            },
        ];
        assert!(validate_registry(&overlap).is_err());
        // Reused step name.
        let reuse = [
            Migration {
                from: 1,
                to: 2,
                name: "a",
                up: noop,
            },
            Migration {
                from: 2,
                to: 3,
                name: "a",
                up: noop,
            },
        ];
        assert!(validate_registry(&reuse).is_err());
    }
}
