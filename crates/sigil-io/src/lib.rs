//! `sigil-io` — getting boards in and out of Sigil.
//!
//! * [`json`] — Sigil's native format: a serde dump of [`sigil_core::Board`]. Works today;
//!   used by tests, the CLI and the WASM API.
//! * [`kicad`] — native `.kicad_pcb` importer (S-expressions; write-back planned in Phase 2).
//! * [`specctra`] — DSN in / SES out, the autorouter exchange format (KiCad ⇄ Freerouting).
//!
//! Pure functions over `&str` / `String` so they work in wasm without a filesystem.

pub mod json;
pub mod kicad;
pub mod sexpr;
pub mod specctra;

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("parse error at {line}:{col}: {msg}")]
    Parse {
        line: usize,
        col: usize,
        msg: String,
    },
    #[error("format not supported yet: {0}")]
    Unsupported(&'static str),
}

/// Formats Sigil can (or will) read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    SigilJson,
    KicadPcb,
    SpecctraDsn,
}

impl Format {
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "json" => Some(Self::SigilJson),
            "kicad_pcb" => Some(Self::KicadPcb),
            "dsn" => Some(Self::SpecctraDsn),
            _ => None,
        }
    }
}

pub fn load(format: Format, src: &str) -> Result<sigil_core::Board, IoError> {
    match format {
        Format::SigilJson => json::from_str(src),
        Format::KicadPcb => kicad::from_str(src),
        Format::SpecctraDsn => specctra::dsn_from_str(src),
    }
}
