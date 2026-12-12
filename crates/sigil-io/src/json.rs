use sigil_core::Board;

use crate::IoError;

pub fn from_str(src: &str) -> Result<Board, IoError> {
    Ok(serde_json::from_str(src)?)
}

pub fn to_string(board: &Board) -> Result<String, IoError> {
    Ok(serde_json::to_string_pretty(board)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_core::{Point, Rect, mm};

    #[test]
    fn roundtrip() {
        let b = Board::with_signal_layers(
            Rect::new(Point::new(0, 0), Point::new(mm(10.0), mm(10.0))),
            4,
        );
        let s = to_string(&b).unwrap();
        assert_eq!(from_str(&s).unwrap(), b);
    }
}
