use std::{
    f64::consts::PI,
    ops::{Add, Div, Sub},
    sync::LazyLock,
};

use crate::position::BlockPos;

pub const EPSILON: f64 = 1.0e-7;

// has to be boxed to avoid a stack overflow on windows when run in debug mode
pub static SIN: LazyLock<Box<[f32; 65536]>> = LazyLock::new(|| {
    (0..65536)
        .map(|i| f64::sin((i as f64) * PI * 2. / 65536.) as f32)
        .collect::<Box<[f32]>>()
        .try_into()
        // network-safe: exactly 65536 values
        .unwrap()
});

/// A sine function that uses a lookup table.
pub fn sin(x: f32) -> f32 {
    let x = x * 10430.378;
    let x = x as i32 as usize & 0xFFFF;
    SIN[x] // network-safe: masked to the table size
}

/// A cosine function that uses a lookup table.
pub fn cos(x: f32) -> f32 {
    let x = x * 10430.378 + 16384.;
    let x = x as i32 as usize & 0xFFFF;
    SIN[x] // network-safe: masked to the table size
}

pub fn binary_search<
    T: Ord + PartialOrd + Add<Output = T> + Sub<Output = T> + Div<Output = T> + From<u8> + Copy,
>(
    mut min: T,
    max: T,
    predicate: impl Fn(T) -> bool,
) -> T {
    let mut diff = max - min;
    while diff > T::from(0) {
        // network-safe: the divisor is 2
        let diff_mid = diff / T::from(2);
        let mid = min + diff_mid;
        if predicate(mid) {
            diff = diff_mid;
        } else {
            min = mid + T::from(1);
            diff = diff - (diff_mid + T::from(1));
        }
    }

    min
}

pub fn lcm(a: u32, b: u32) -> u64 {
    // gcd is 0 only for lcm(0, 0), which is 0
    let Some(b_over_gcd) = b.checked_div(gcd(a, b)) else {
        return 0;
    };
    (a as u64) * b_over_gcd as u64
}
pub fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        // network-safe: the loop runs only while b != 0
        b = a % b;
        a = t;
    }
    a
}

pub fn lerp<T: num_traits::Float>(amount: T, a: T, b: T) -> T {
    a + amount * (b - a)
}

pub fn ceil_log2(x: u32) -> u32 {
    u32::BITS - x.saturating_sub(1).leading_zeros()
}

/// The fractional part of `x`, as vanilla's `Mth.frac`: `x - floor(x)`, so
/// it's in `0.0..=1.0` for a negative `x` too (`fract(-0.25)` is `0.75`).
///
/// For every `x` a `long` can hold this is bit for bit what vanilla computes.
/// Past that, vanilla's `(long)` cast saturates and its result is no fraction
/// anymore; here it stays one (0, every such `f64` is whole).
pub fn fract(x: f64) -> f64 {
    // `+ 0.0` turns the -0.0 that `floor(-0.0)` gives into 0.0, as vanilla's
    // floor (a long) has no negative zero: fract(-0.0) is -0.0 there
    x - (x.floor() + 0.0)
}

// these are copied from the java standard library, we don't calculate the
// consts ourself to make sure it's the same as java
pub fn to_radians(degrees: f64) -> f64 {
    degrees * 0.017453292519943295
}
pub fn to_degrees(radians: f64) -> f64 {
    radians * 57.29577951308232
}

/// Returns either -1, 0, or 1, depending on whether the number is negative,
/// zero, or positive.
///
/// This function exists because f64::signum doesn't check for 0.
pub fn sign(num: f64) -> f64 {
    if num == 0. { 0. } else { num.signum() }
}
pub fn sign_as_int(num: f64) -> i32 {
    if num == 0. { 0 } else { num.signum() as i32 }
}

/// The smallest integer that is at least `x`, as vanilla's `Mth.lceil`.
///
/// The cast saturates, and so does the result: an `x` past `i64::MAX` gives
/// `i64::MAX` (vanilla wraps to `Long.MIN_VALUE` there), and NaN gives 0.
pub fn ceil_long(x: f64) -> i64 {
    let x_i64 = x as i64;
    if x > x_i64 as f64 {
        x_i64.saturating_add(1)
    } else {
        x_i64
    }
}

pub fn equal(a: f64, b: f64) -> bool {
    (b - a).abs() < 1.0e-5
}

/// Hashes the given block position.
pub fn get_seed(pos: BlockPos) -> i64 {
    let seed = ((pos.x.wrapping_mul(3129871)) as i64)
        ^ ((pos.z as i64).wrapping_mul(116129781))
        ^ (pos.y as i64);
    let seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(42317861)
        .wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gcd() {
        assert_eq!(gcd(0, 0), 0);
        assert_eq!(gcd(1, 1), 1);

        assert_eq!(gcd(0, 1), 1);
        assert_eq!(gcd(1, 0), 1);

        assert_eq!(gcd(12, 8), 4);
        assert_eq!(gcd(8, 12), 4);

        assert_eq!(gcd(12, 9), 3);
        assert_eq!(gcd(9, 12), 3);

        assert_eq!(gcd(12, 7), 1);
        assert_eq!(gcd(7, 12), 1);
    }

    /// `Mth.frac`: `d - (double)Mth.lfloor(d)`, with `lfloor` as
    /// `long l = (long)d; return d < (double)l ? l - 1L : l;`
    fn vanilla_frac(x: f64) -> f64 {
        let l = x as i64;
        let floor = if x < l as f64 { l.wrapping_sub(1) } else { l };
        x - floor as f64
    }

    #[test]
    fn fract_is_vanillas_for_every_position_a_long_holds() {
        assert_eq!(fract(1.25), 0.25);
        assert_eq!(fract(-0.25), 0.75);
        assert_eq!(fract(-1.5), 0.5);
        assert_eq!(fract(-3.0), 0.0);
        let mut samples = vec![
            0.0,
            -0.0,
            0.5,
            -0.5,
            1.0,
            -1.0,
            f64::MIN_POSITIVE,
            -f64::MIN_POSITIVE,
            1.0e-300,
            -1.0e-300,
            29_999_999.999_999_9,
            -29_999_999.999_999_9,
            4_503_599_627_370_495.5,
            -4_503_599_627_370_495.5,
            9.0e18,
            -9.0e18,
        ];
        // a spread of ordinary coordinates, both signs
        let mut x = -3.0e7;
        while x < 3.0e7 {
            samples.push(x);
            x += 12_345.678_901_234_5;
        }
        for x in samples {
            let (got, want) = (fract(x), vanilla_frac(x));
            assert_eq!(got.to_bits(), want.to_bits(), "fract({x}): {got} != {want}");
            assert!((0.0..=1.0).contains(&got), "fract({x}) = {got}");
        }
    }

    #[test]
    fn fract_stays_a_fraction_past_the_longs() {
        // vanilla's saturated cast gives about 1e300 here
        for x in [1.0e300, -1.0e300, 9.3e18, -9.3e18, f64::MAX, f64::MIN] {
            assert_eq!(fract(x), 0.0, "fract({x})");
        }
        assert!(fract(f64::NAN).is_nan());
    }

    #[test]
    fn ceil_long_saturates() {
        assert_eq!(ceil_long(1.2), 2);
        assert_eq!(ceil_long(2.0), 2);
        assert_eq!(ceil_long(-1.2), -1);
        assert_eq!(ceil_long(-0.0), 0);
        // `i64::MAX + 1` overflowed here (a panic in a debug build)
        assert_eq!(ceil_long(1.0e300), i64::MAX);
        assert_eq!(ceil_long(f64::INFINITY), i64::MAX);
        assert_eq!(ceil_long(9_223_372_036_854_775_807.0), i64::MAX);
        assert_eq!(ceil_long(-1.0e300), i64::MIN);
        assert_eq!(ceil_long(f64::NEG_INFINITY), i64::MIN);
        assert_eq!(ceil_long(f64::NAN), 0);
    }

    #[test]
    fn test_sin() {
        const PI: f32 = std::f32::consts::PI;
        // check that they're close enough
        fn assert_sin_eq_enough(number: f32) {
            let a = sin(number);
            let b = f32::sin(number);
            assert!((a - b).abs() < 0.01, "sin({number}) failed, {a} != {b}");
        }
        assert_sin_eq_enough(0.0);
        assert_sin_eq_enough(PI / 2.0);
        assert_sin_eq_enough(PI);
        assert_sin_eq_enough(PI * 2.0);
        assert_sin_eq_enough(PI * 3.0 / 2.0);
        assert_sin_eq_enough(-PI / 2.0);
        assert_sin_eq_enough(-PI);
        assert_sin_eq_enough(-PI * 2.0);
        assert_sin_eq_enough(-PI * 3.0 / 2.0);
    }
}
