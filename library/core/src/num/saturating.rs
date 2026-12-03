//! Integer arithmetic that clamps overflow to the representable range.
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Saturating<T>(pub T);
impl<T: crate::fmt::Debug> crate::fmt::Debug for Saturating<T> {
    fn fmt(&self, f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result {self.0.fmt(f)}
}
impl<T: crate::fmt::Display> crate::fmt::Display for Saturating<T> {
    fn fmt(&self, f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result {self.0.fmt(f)}
}

integer_wrapper_formats!(Saturating);

macro_rules! saturating_integer {
    ($ty:ty) => {
        impl Saturating<$ty> {
            pub const MIN:Self=Self(<$ty>::MIN);
            pub const MAX:Self=Self(<$ty>::MAX);
            pub const BITS: u32 = <$ty>::BITS;
            pub const fn pow(self,exp:u32)->Self {Self(self.0.saturating_pow(exp))}
            pub const fn count_ones(self) -> u32 { self.0.count_ones() }
            pub const fn count_zeros(self) -> u32 { self.0.count_zeros() }
            pub const fn leading_zeros(self) -> u32 { self.0.leading_zeros() }
            pub const fn trailing_zeros(self) -> u32 { self.0.trailing_zeros() }
            pub const fn rotate_left(self, n: u32) -> Self { Self(self.0.rotate_left(n)) }
            pub const fn rotate_right(self, n: u32) -> Self { Self(self.0.rotate_right(n)) }
            pub const fn swap_bytes(self) -> Self { Self(self.0.swap_bytes()) }
            pub const fn reverse_bits(self) -> Self { Self(self.0.reverse_bits()) }
            pub const fn from_be(value: Self) -> Self { Self(<$ty>::from_be(value.0)) }
            pub const fn from_le(value: Self) -> Self { Self(<$ty>::from_le(value.0)) }
            pub const fn to_be(self) -> Self { Self(self.0.to_be()) }
            pub const fn to_le(self) -> Self { Self(self.0.to_le()) }
        }
        impl crate::ops::Add for Saturating<$ty> {
            type Output=Self;
            fn add(self,rhs:Self)->Self {Self(self.0.saturating_add(rhs.0))}
        }
        impl crate::ops::AddAssign for Saturating<$ty> {
            fn add_assign(&mut self,rhs:Self) {*self=*self + rhs;}
        }
        impl crate::ops::Sub for Saturating<$ty> {
            type Output=Self;
            fn sub(self,rhs:Self)->Self {Self(self.0.saturating_sub(rhs.0))}
        }
        impl crate::ops::SubAssign for Saturating<$ty> {
            fn sub_assign(&mut self,rhs:Self) {*self=*self - rhs;}
        }
        impl crate::ops::Mul for Saturating<$ty> {
            type Output=Self;
            fn mul(self,rhs:Self)->Self {Self(self.0.saturating_mul(rhs.0))}
        }
        impl crate::ops::MulAssign for Saturating<$ty> {
            fn mul_assign(&mut self,rhs:Self) {*self=*self * rhs;}
        }
        impl crate::ops::Div for Saturating<$ty> {
            type Output=Self;
            fn div(self,rhs:Self)->Self {Self(self.0.saturating_div(rhs.0))}
        }
        impl crate::ops::DivAssign for Saturating<$ty> {
            fn div_assign(&mut self,rhs:Self) {*self=*self / rhs;}
        }
        impl crate::ops::Rem for Saturating<$ty> {
            type Output=Self;
            fn rem(self,rhs:Self)->Self {Self(self.0.checked_rem(rhs.0).expect("attempt to calculate the remainder with overflow or a divisor of zero"))}
        }
        impl crate::ops::RemAssign for Saturating<$ty> {
            fn rem_assign(&mut self,rhs:Self) {*self=*self % rhs;}
        }
        impl crate::ops::BitAnd for Saturating<$ty> {
            type Output = Self;

            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
        impl crate::ops::BitOr for Saturating<$ty> {
            type Output = Self;

            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl crate::ops::BitXor for Saturating<$ty> {
            type Output = Self;

            fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) }
        }
        impl crate::ops::BitAndAssign for Saturating<$ty> {
            fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; }
        }
        impl crate::ops::BitOrAssign for Saturating<$ty> {
            fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl crate::ops::BitXorAssign for Saturating<$ty> {
            fn bitxor_assign(&mut self, rhs: Self) { self.0 ^= rhs.0; }
        }
        impl crate::ops::Not for Saturating<$ty> {
            type Output = Self;

            fn not(self) -> Self { Self(!self.0) }
        }
        impl crate::ops::Not for &Saturating<$ty> {
            type Output = Saturating<$ty>;

            fn not(self) -> Self::Output { !*self }
        }
        integer_wrapper_ops!(Saturating, $ty;
            Add add AddAssign add_assign, Sub sub SubAssign sub_assign,
            Mul mul MulAssign mul_assign, Div div DivAssign div_assign,
            Rem rem RemAssign rem_assign, BitAnd bitand BitAndAssign bitand_assign,
            BitOr bitor BitOrAssign bitor_assign, BitXor bitxor BitXorAssign bitxor_assign);
    };
}
saturating_integer!(u8);
saturating_integer!(u16);
saturating_integer!(u32);
saturating_integer!(u64);
saturating_integer!(u128);
saturating_integer!(usize);
saturating_integer!(i8);
saturating_integer!(i16);
saturating_integer!(i32);
saturating_integer!(i64);
saturating_integer!(i128);
saturating_integer!(isize);

macro_rules! signed_methods {
    ($($ty:ty),+) => {$(
        impl Saturating<$ty> {
            pub const fn abs(self) -> Self { Self(self.0.saturating_abs()) }
            pub const fn signum(self) -> Self { Self(self.0.signum()) }
            pub const fn is_positive(self) -> bool { self.0.is_positive() }
            pub const fn is_negative(self) -> bool { self.0.is_negative() }
        }
        impl crate::ops::Neg for Saturating<$ty> {
            type Output = Self;

            fn neg(self) -> Self { Self(self.0.saturating_neg()) }
        }
        impl crate::ops::Neg for &Saturating<$ty> {
            type Output = Saturating<$ty>;

            fn neg(self) -> Self::Output { -*self }
        }
    )+};
}
signed_methods!(i8, i16, i32, i64, i128, isize);

macro_rules! unsigned_methods {
    ($($ty:ty),+) => {$(impl Saturating<$ty> {
        pub const fn is_power_of_two(self) -> bool { self.0.is_power_of_two() }
    })+};
}
unsigned_methods!(u8, u16, u32, u64, u128, usize);
integer_wrapper_accumulation!(Saturating, u8, u16, u32, u64, u128, usize);
