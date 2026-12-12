//! Store file format (§1.7): the version guard and magic probe —
//! [`FORMAT_VERSION`], [`FormatInfo`], [`probe_format`].

use std::io::Read;
use std::path::Path;

use super::errors::StoreError;

/// Exact-match format version guard target (§1.7): DoltLite beta froze
/// `CHUNK_STORE_VERSION = 12`. Readers refuse any other version — no
/// reinterpretation; T7 owns the migration chain.
pub const FORMAT_VERSION: u32 = 12;

/// File magic `DLTC` (u32 `0x444C5443` little-endian ⇒ bytes `43 54 4c 44`).
const MAGIC: [u8; 4] = [0x43, 0x54, 0x4c, 0x44];

/// What [`probe_format`] read from a file header, without opening the engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FormatInfo {
    /// The four magic bytes (must equal `DLTC` encoded little-endian).
    pub magic: [u8; 4],
    /// Format version byte found at offset 4.
    pub version: u32,
}

/// Read the file header (pure file I/O, no engine): magic check + version
/// byte. Testable on synthetic bytes. A missing/short/non-DoltLite file is
/// [`StoreError::NotDoltLiteFile`]; version mismatch is checked by callers
/// ([`Store::create`]/[`Store::open`]) so the refusal names the found version.
pub fn probe_format(path: &Path) -> Result<FormatInfo, StoreError> {
    let mut file = std::fs::File::open(path).map_err(StoreError::Io)?;
    let mut buf = [0u8; 5];
    let n = file.read(&mut buf).map_err(StoreError::Io)?;
    if n < 5 || buf[..4] != MAGIC {
        return Err(StoreError::NotDoltLiteFile {
            path: path.display().to_string(),
        });
    }
    Ok(FormatInfo {
        magic: [buf[0], buf[1], buf[2], buf[3]],
        version: u32::from(buf[4]),
    })
}
