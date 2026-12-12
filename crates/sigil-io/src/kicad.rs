//! KiCad `.kicad_pcb` reader/writer. TODO(phase 2): S-expression parser, footprints → pads,
//! net classes → rules, write back `segment` / `via` items.

use sigil_core::Board;

use crate::IoError;

pub fn from_str(_src: &str) -> Result<Board, IoError> {
    Err(IoError::Unsupported("KiCad .kicad_pcb import"))
}
