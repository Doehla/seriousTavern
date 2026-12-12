//! [`Provenance`] (§1.5): where a chronicle record came from, plus its
//! TEXT row form (OQ-6: strict typed enums with serde).

use serde::{Deserialize, Serialize};

use super::error::ChronicleError;

/// Event provenance (§1.5): where a record came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    /// Directly observed in play.
    Observed,
    /// Produced by simulation.
    Simulated,
    /// Written by an author.
    Authored,
}

impl Provenance {
    /// Parse the stored TEXT form; unknown strings are a [`ChronicleError`].
    pub fn parse(raw: &str) -> Result<Provenance, ChronicleError> {
        // The stored TEXT is the bare lowercase form (see
        // `provenance_to_text`) — not JSON-quoted.
        match raw {
            "observed" => Ok(Provenance::Observed),
            "simulated" => Ok(Provenance::Simulated),
            "authored" => Ok(Provenance::Authored),
            _ => Err(ChronicleError::InvalidProvenance {
                value: raw.to_string(),
            }),
        }
    }
}

/// TEXT form of a [`Provenance`] (matches the serde lowercase rename).
pub(super) fn provenance_to_text(p: Provenance) -> &'static str {
    match p {
        Provenance::Observed => "observed",
        Provenance::Simulated => "simulated",
        Provenance::Authored => "authored",
    }
}
