//! Display scale defaults and logical-size math.
//!
//! Any scale in the supported 0.5 to 4.0 range is accepted; the UI and
//! installer presets are suggestions only.

/// The default scale for the Duo panels.
pub const DEFAULT_DISPLAY_SCALE: f64 = crate::models::DEFAULT_SCALE_FACTOR;

/// Logical pixels covered by `physical` pixels at `scale`, rounded up so a
/// neighbour placed after it never overlaps (1800 / 1.75 = 1028.57 -> 1029).
/// Float noise is not a fraction: at 5/3 reported as f32, 1800 / 1.6666666 is
/// 1080.00002, which is 1080, not 1081.
pub fn ceil_logical_pixels(physical: f64, scale: f64) -> i64 {
    let exact = physical / scale.max(0.1);
    (exact - exact.abs() * 1e-6).ceil() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scale_is_easy_decimal_1_75() {
        assert_eq!(DEFAULT_DISPLAY_SCALE, 1.75);
    }

    #[test]
    fn logical_pixels_ignore_float_noise_but_round_real_fractions_up() {
        assert_eq!(ceil_logical_pixels(1800.0, 1.6666666269302368), 1080);
        assert_eq!(ceil_logical_pixels(1800.0, 1.6666666), 1080);
        assert_eq!(ceil_logical_pixels(1800.0, 5.0 / 3.0), 1080);
        assert_eq!(ceil_logical_pixels(1800.0, 1.6583333333333334), 1086);
        assert_eq!(ceil_logical_pixels(1800.0, 1.66), 1085);
        assert_eq!(ceil_logical_pixels(1800.0, 1.75), 1029);
        assert_eq!(ceil_logical_pixels(2880.0, 1.75), 1646);
        assert_eq!(ceil_logical_pixels(1800.0, 1.5), 1200);
    }
}
