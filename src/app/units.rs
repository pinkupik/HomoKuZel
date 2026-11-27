//! Formatting of physical quantities for display.

const CENTIMETRES_PER_METRE: f64 = 100.0;

/// A length in metres shown in centimetres, e.g. `0.054` -> `"5.4 cm"`.
pub fn format_cm(metres: f64) -> String {
    format!("{:.1} cm", metres * CENTIMETRES_PER_METRE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_centimetres_with_one_decimal() {
        assert_eq!(format_cm(0.054), "5.4 cm");
        assert_eq!(format_cm(1.0), "100.0 cm");
    }
}
