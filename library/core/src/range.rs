//! Range values that create an iterator on demand.

use crate::cmp::PartialOrd;
use crate::fmt::{self, Debug, Formatter};
use crate::iter::{DoubleEndedIterator, ExactSizeIterator, FusedIterator, Step};
use crate::ops::Bound::{self, Excluded, Included, Unbounded};
use crate::ops::RangeBounds;

/// The range types produced by Rust 2024 range expressions.
pub mod legacy {
    pub use crate::ops::{Range, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};
}

pub use crate::ops::{RangeFull, RangeTo};

/// A range with an included start and an excluded end.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Range<T> {
    pub start: T,
    pub end: T,
}

/// A range with an included start and last element.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RangeInclusive<T> {
    pub start: T,
    pub last: T,
}

/// A range with an included start and no upper bound.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RangeFrom<T> {
    pub start: T,
}

/// A range with an included last element and no lower bound.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RangeToInclusive<T> {
    pub last: T,
}

macro_rules! contains {
    ($($range:ident),+) => {
        $(impl<T: PartialOrd<T>> $range<T> {
            pub fn contains<U: ?Sized>(&self, item: &U) -> bool
            where T: PartialOrd<U>, U: PartialOrd<T>,
            {
                RangeBounds::<T>::contains(self, item)
            }
        })+
    };
}
contains!(Range, RangeInclusive, RangeFrom, RangeToInclusive);

impl<T: PartialOrd<T>> Range<T> {
    pub fn is_empty(&self) -> bool {
        !(self.start < self.end)
    }
}
impl<T: PartialOrd<T>> RangeInclusive<T> {
    pub fn is_empty(&self) -> bool {
        !(self.start <= self.last)
    }
}

impl<T: Debug> Debug for Range<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.start.fmt(f)?;
        f.write_str("..")?;
        self.end.fmt(f)
    }
}
impl<T: Debug> Debug for RangeInclusive<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.start.fmt(f)?;
        f.write_str("..=")?;
        self.last.fmt(f)
    }
}
impl<T: Debug> Debug for RangeFrom<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.start.fmt(f)?;
        f.write_str("..")
    }
}
impl<T: Debug> Debug for RangeToInclusive<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("..=")?;
        self.last.fmt(f)
    }
}

impl<T> RangeBounds<T> for Range<T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(&self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Excluded(&self.end)
    }
}
impl<T> RangeBounds<T> for Range<&T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Excluded(self.end)
    }
}
impl<T> RangeBounds<T> for RangeInclusive<T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(&self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Included(&self.last)
    }
}
impl<T> RangeBounds<T> for RangeInclusive<&T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Included(self.last)
    }
}
impl<T> RangeBounds<T> for RangeFrom<T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(&self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Unbounded
    }
}
impl<T> RangeBounds<T> for RangeFrom<&T> {
    fn start_bound(&self) -> Bound<&T> {
        Included(self.start)
    }
    fn end_bound(&self) -> Bound<&T> {
        Unbounded
    }
}
impl<T> RangeBounds<T> for RangeToInclusive<T> {
    fn start_bound(&self) -> Bound<&T> {
        Unbounded
    }
    fn end_bound(&self) -> Bound<&T> {
        Included(&self.last)
    }
}
impl<T> RangeBounds<T> for RangeToInclusive<&T> {
    fn start_bound(&self) -> Bound<&T> {
        Unbounded
    }
    fn end_bound(&self) -> Bound<&T> {
        Included(self.last)
    }
}

impl<T> From<legacy::Range<T>> for Range<T> {
    fn from(range: legacy::Range<T>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}
impl<T> From<Range<T>> for legacy::Range<T> {
    fn from(range: Range<T>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}
impl<T> From<legacy::RangeInclusive<T>> for RangeInclusive<T> {
    fn from(range: legacy::RangeInclusive<T>) -> Self {
        assert!(
            !range.exhausted,
            "attempted to convert from an exhausted `legacy::RangeInclusive`"
        );
        let (start, last) = range.into_inner();
        Self { start, last }
    }
}
impl<T> From<RangeInclusive<T>> for legacy::RangeInclusive<T> {
    fn from(range: RangeInclusive<T>) -> Self {
        Self::new(range.start, range.last)
    }
}
impl<T> From<legacy::RangeFrom<T>> for RangeFrom<T> {
    fn from(range: legacy::RangeFrom<T>) -> Self {
        Self { start: range.start }
    }
}
impl<T> From<RangeFrom<T>> for legacy::RangeFrom<T> {
    fn from(range: RangeFrom<T>) -> Self {
        Self { start: range.start }
    }
}
impl<T> From<legacy::RangeToInclusive<T>> for RangeToInclusive<T> {
    fn from(range: legacy::RangeToInclusive<T>) -> Self {
        Self { last: range.end }
    }
}
impl<T> From<RangeToInclusive<T>> for legacy::RangeToInclusive<T> {
    fn from(range: RangeToInclusive<T>) -> Self {
        Self { end: range.last }
    }
}

macro_rules! iterators {
    ($range:ident, $iter:ident) => {
        #[derive(Clone, Debug)]
        pub struct $iter<T>(legacy::$range<T>);

        impl<T: Step> $range<T> {
            pub fn iter(&self) -> $iter<T> {
                (*self).into_iter()
            }
        }
        impl<T: Step> IntoIterator for $range<T> {
            type Item = T;
            type IntoIter = $iter<T>;

            fn into_iter(self) -> Self::IntoIter {
                $iter(legacy::$range::from(self))
            }
        }
        impl<T: Step> Iterator for $iter<T> {
            type Item = T;
            const __TRUSTED_LEN: bool = true;

            fn next(&mut self) -> Option<T> {
                self.0.next()
            }
            fn size_hint(&self) -> (usize, Option<usize>) {
                self.0.size_hint()
            }
        }
        impl<T: Step> DoubleEndedIterator for $iter<T> {
            fn next_back(&mut self) -> Option<T> {
                self.0.next_back()
            }
        }
        impl<T: Step> FusedIterator for $iter<T> {}
    };
}
iterators!(Range, RangeIter);
iterators!(RangeInclusive, RangeInclusiveIter);

macro_rules! exact_len {
    ($iter:ident: $($ty:ty),+) => { $(impl ExactSizeIterator for $iter<$ty> {})+ };
}
exact_len!(RangeIter: usize, u8, u16, isize, i8, i16);
exact_len!(RangeInclusiveIter: u8, i8);

/// A by-value iterator starting at a range's included lower bound.
#[derive(Clone)]
pub struct RangeFromIter<T> {
    start: T,
}

impl<T: Debug> Debug for RangeFromIter<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeFromIter")
            .field("start", &self.start)
            .field("exhausted", &false)
            .finish()
    }
}

impl<T: Step> RangeFrom<T> {
    pub fn iter(&self) -> RangeFromIter<T> {
        (*self).into_iter()
    }
}

impl<T: Step> IntoIterator for RangeFrom<T> {
    type Item = T;
    type IntoIter = RangeFromIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        RangeFromIter { start: self.start }
    }
}

impl<T: Step> Iterator for RangeFromIter<T> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        let value = self.start;
        self.start = value.forward_one();
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (usize::MAX, None)
    }
}

impl<T: Step> FusedIterator for RangeFromIter<T> {}

macro_rules! address_step {
    ($address:ty, $bits:ty) => {
        impl Step for $address {
            fn forward_one(self) -> Self {
                Self::from_bits(
                    self.to_bits()
                        .checked_add(1)
                        .expect("overflow in `Step::forward`"),
                )
            }

            fn backward_one(self) -> Self {
                Self::from_bits(self.to_bits().wrapping_sub(1))
            }

            fn steps_between(start: &Self, end: &Self) -> (usize, Option<usize>) {
                <$bits as Step>::steps_between(&start.to_bits(), &end.to_bits())
            }

            fn __forward_unchecked(self, n: usize) -> Self {
                // An open range may step past the last address.
                let bits = match <$bits>::try_from(n) {
                    Ok(n) => self.to_bits().checked_add(n),
                    Err(_) => None,
                };
                Self::from_bits(bits.expect("overflow in `Step::forward`"))
            }

            fn __backward_unchecked(self, n: usize) -> Self {
                Self::from_bits(self.to_bits().wrapping_sub(n as $bits))
            }
        }
    };
}
address_step!(crate::net::Ipv4Addr, u32);
address_step!(crate::net::Ipv6Addr, u128);
