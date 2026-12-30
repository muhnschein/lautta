// SPDX-License-Identifier: LGPL-2.1-or-later
pub trait Num: Copy {
    fn to_u8(self) -> u8;
    fn to_u16(self) -> u16;
    fn to_u32(self) -> u32;
    fn to_u64(self) -> u64;
    fn to_usize(self) -> usize;
    fn to_i32(self) -> i32;
    fn to_i64(self) -> i64;
    fn to_f32(self) -> f32;
    fn to_f64(self) -> f64;
}

macro_rules! clamped {
    ($($method:ident $to:ty),*) => {
        $(
            #[inline]
            fn $method(self) -> $to {
                <$to>::try_from(self).unwrap_or(if self > 0 { <$to>::MAX } else { <$to>::MIN })
            }
        )*
    };
}

macro_rules! cast {
    ($($method:ident $to:ty),*) => {
        $(
            #[inline]
            fn $method(self) -> $to {
                self as $to
            }
        )*
    };
}

macro_rules! whole_numbers {
    ($($from:ty),*) => {
        $(
            #[allow(clippy::cast_lossless, clippy::cast_precision_loss)]
            impl Num for $from {
                clamped!(to_u8 u8, to_u16 u16, to_u32 u32, to_u64 u64, to_usize usize, to_i32 i32, to_i64 i64);
                cast!(to_f32 f32, to_f64 f64);
            }
        )*
    };
}

whole_numbers!(u8, u16, u32, u64, u128, usize, i32, i64);

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
impl Num for f32 {
    cast!(to_u8 u8, to_u16 u16, to_u32 u32, to_u64 u64, to_usize usize, to_i32 i32, to_i64 i64);

    #[inline]
    fn to_f32(self) -> f32 {
        self
    }

    #[inline]
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
impl Num for f64 {
    cast!(to_u8 u8, to_u16 u16, to_u32 u32, to_u64 u64, to_usize usize, to_i32 i32, to_i64 i64, to_f32 f32);

    #[inline]
    fn to_f64(self) -> f64 {
        self
    }
}

pub trait At<T> {
    fn at(&self, index: usize) -> T;
    fn put(&mut self, index: usize, value: T);
}

impl<T: Copy + Default> At<T> for [T] {
    #[inline]
    fn at(&self, index: usize) -> T {
        self.get(index).copied().unwrap_or_default()
    }

    #[inline]
    fn put(&mut self, index: usize, value: T) {
        if let Some(slot) = self.get_mut(index) {
            *slot = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{At as _, Num as _};

    #[test]
    fn a_place_past_the_end_reads_as_zero_and_keeps_nothing() {
        let mut list = [1_u8, 2];
        list.put(1, 7);
        list.put(2, 9);
        assert_eq!(list, [1, 7]);
        assert_eq!((list.at(1), list.at(2)), (7, 0));
    }

    #[test]
    fn a_number_that_fits_stays_the_same() {
        assert_eq!(300_usize.to_i32(), 300);
        assert_eq!((-7_i64).to_i32(), -7);
        assert_eq!(65_535_i64.to_u16(), 65_535);
        assert_eq!(1_u8.to_u64(), 1);
    }

    #[test]
    fn a_number_too_large_becomes_the_largest() {
        assert_eq!(u64::MAX.to_i64(), i64::MAX);
        assert_eq!(usize::MAX.to_i32(), i32::MAX);
        assert_eq!(256_u32.to_u8(), 255);
        assert_eq!(1e12_f64.to_i32(), i32::MAX);
    }

    #[test]
    fn a_number_too_small_becomes_the_smallest() {
        assert_eq!((-1_i32).to_usize(), 0);
        assert_eq!(i64::MIN.to_i32(), i32::MIN);
        assert_eq!((-0.5_f32).to_u32(), 0);
    }

    #[test]
    fn fractions_are_cut_and_no_number_is_zero() {
        assert_eq!(2.9_f64.to_u8(), 2);
        assert_eq!((-2.9_f32).to_i32(), -2);
        assert_eq!(f32::NAN.to_usize(), 0);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn whole_numbers_become_fractions() {
        assert_eq!(3_usize.to_f32(), 3.0);
        assert_eq!((-3_i64).to_f64(), -3.0);
        assert_eq!(0.5_f64.to_f32(), 0.5);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn a_fraction_stays_the_same() {
        assert_eq!(2.5_f32.to_f32(), 2.5);
        assert_eq!(2.5_f32.to_f64(), 2.5);
        assert_eq!(2.5_f64.to_f64(), 2.5);
    }
}
