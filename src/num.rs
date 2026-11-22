//! Float helpers that never panic.
//!
//! `f32::clamp` and `f64::clamp` panic when a bound is NaN or the bounds
//! are inverted, which a data-dependent bound can make happen on hostile
//! input. They are banned by `clippy.toml` (`disallowed-methods`); use
//! [`ClampSafe::clamp_safe`] instead.

/// A panic-free `clamp` for floats.
pub(crate) trait ClampSafe: Sized {
    /// `self` limited to `lo..=hi`, with exactly the results of `clamp`
    /// whenever `clamp` does not panic: a NaN `self` stays NaN (callers that
    /// cast or index must still handle it). A NaN bound is ignored, and
    /// with inverted bounds the result is `hi` or `lo`, never a panic.
    fn clamp_safe(self, lo: Self, hi: Self) -> Self;
}

macro_rules! impl_clamp_safe {
    ($($t:ty),*) => {$(
        impl ClampSafe for $t {
            #[inline]
            fn clamp_safe(self, lo: $t, hi: $t) -> $t {
                // The same comparisons as `clamp`, minus its assertion.
                let mut v = self;
                if v < lo {
                    v = lo;
                }
                if v > hi {
                    v = hi;
                }
                v
            }
        }
    )*};
}

impl_clamp_safe!(f32, f64);

#[cfg(test)]
mod tests {
    use super::ClampSafe;

    #[test]
    #[expect(clippy::disallowed_methods, reason = "compares against the std clamp")]
    fn matches_clamp_where_clamp_does_not_panic() {
        let vals = [
            f32::NEG_INFINITY,
            -3e38,
            -1.0,
            -0.0,
            0.0,
            0.25,
            1.0,
            3e38,
            f32::INFINITY,
            f32::NAN,
        ];
        for &v in &vals {
            for &lo in &vals {
                for &hi in &vals {
                    if lo.is_nan() || hi.is_nan() || lo > hi {
                        continue;
                    }
                    let (a, b) = (v.clamp_safe(lo, hi), v.clamp(lo, hi));
                    assert!(
                        a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
                        "{v} {lo} {hi}"
                    );
                    let (a, b) = (
                        f64::from(v).clamp_safe(f64::from(lo), f64::from(hi)),
                        f64::from(v).clamp(f64::from(lo), f64::from(hi)),
                    );
                    assert!(
                        a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
                        "{v} {lo} {hi}"
                    );
                }
            }
        }
    }

    #[test]
    fn never_panics_on_bad_bounds() {
        assert_eq!(0.5_f32.clamp_safe(0.0, f32::NAN), 0.5);
        assert_eq!(0.5_f32.clamp_safe(f32::NAN, 0.25), 0.25);
        assert_eq!(0.5_f32.clamp_safe(1.0, 0.0), 0.0);
        assert_eq!(2.0_f64.clamp_safe(f64::NAN, f64::NAN), 2.0);
        assert!(f32::NAN.clamp_safe(0.0, 1.0).is_nan());
    }
}
