//! Length units. Integer nanometres everywhere; floats only at the edges (UI, file formats).

/// Length in nanometres. `i64` gives ±9.2 km of range — plenty for a PCB.
pub type Nm = i64;

pub const NM_PER_UM: Nm = 1_000;
pub const NM_PER_MM: Nm = 1_000_000;
pub const NM_PER_MIL: Nm = 25_400;

/// Millimetres → nanometres (rounded).
pub fn mm(v: f64) -> Nm {
    (v * NM_PER_MM as f64).round() as Nm
}

/// Nanometres → millimetres.
pub fn to_mm(v: Nm) -> f64 {
    v as f64 / NM_PER_MM as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mm_roundtrip() {
        assert_eq!(mm(0.15), 150_000);
        assert_eq!(to_mm(mm(1.27)), 1.27);
    }
}
