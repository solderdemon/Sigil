//! Specctra DSN (input) / SES (output). Lets Sigil act as an external autorouter for any
//! EDA tool that speaks the format (KiCad, Altium, …). TODO(phase 2).

use sigil_core::Board;

use crate::IoError;

pub fn dsn_from_str(_src: &str) -> Result<Board, IoError> {
    Err(IoError::Unsupported("Specctra DSN import"))
}
