//! Integer operations with explicit overflow behavior.

macro_rules! strict_binary {
    ($name:ident, $checked:ident, $arg:ty, $message:literal) => {
        #[must_use]
        #[track_caller]
        pub const fn $name(self, rhs: $arg) -> Self {
            match self.$checked(rhs) {
                Some(result) => result,
                None => panic!($message),
            }
        }
    };
}

macro_rules! strict_unary {
    ($name:ident, $checked:ident, $message:literal) => {
        #[must_use]
        #[track_caller]
        pub const fn $name(self) -> Self {
            match self.$checked() {
                Some(result) => result,
                None => panic!($message),
            }
        }
    };
}

macro_rules! common {
    ($ty:ty) => {
        impl $ty {
            strict_binary!(
                strict_add,
                checked_add,
                Self,
                "attempt to add with overflow"
            );
            strict_binary!(
                strict_sub,
                checked_sub,
                Self,
                "attempt to subtract with overflow"
            );
            strict_binary!(
                strict_mul,
                checked_mul,
                Self,
                "attempt to multiply with overflow"
            );
            strict_binary!(
                strict_pow,
                checked_pow,
                u32,
                "attempt to exponentiate with overflow"
            );
            strict_binary!(
                strict_shl,
                checked_shl,
                u32,
                "attempt to shift left with overflow"
            );
            strict_binary!(
                strict_shr,
                checked_shr,
                u32,
                "attempt to shift right with overflow"
            );
            strict_unary!(strict_neg, checked_neg, "attempt to negate with overflow");

            #[must_use]
            #[track_caller]
            pub const fn strict_div(self, rhs: Self) -> Self {
                self / rhs
            }
            #[must_use]
            #[track_caller]
            pub const fn strict_rem(self, rhs: Self) -> Self {
                self % rhs
            }
            #[must_use]
            #[track_caller]
            pub const fn strict_div_euclid(self, rhs: Self) -> Self {
                self.div_euclid(rhs)
            }
            #[must_use]
            #[track_caller]
            pub const fn strict_rem_euclid(self, rhs: Self) -> Self {
                self.rem_euclid(rhs)
            }

            pub const fn highest_one(self) -> Option<u32> {
                if self == 0 {
                    None
                } else {
                    Some(Self::BITS - 1 - self.leading_zeros())
                }
            }

            pub const fn lowest_one(self) -> Option<u32> {
                if self == 0 {
                    None
                } else {
                    Some(self.trailing_zeros())
                }
            }

            pub const fn isolate_highest_one(self) -> Self {
                match self.highest_one() {
                    Some(bit) => (1 as Self) << bit,
                    None => 0,
                }
            }
        }
    };
}

macro_rules! signed_unsigned {
    ($($signed:ty => $unsigned:ty),+) => {
        $(
            common!($signed);
            common!($unsigned);

            impl $signed {
                strict_unary!(strict_abs, checked_abs, "attempt to negate with overflow");
                strict_binary!(strict_add_unsigned, checked_add_unsigned, $unsigned,
                               "attempt to add with overflow");
                strict_binary!(strict_sub_unsigned, checked_sub_unsigned, $unsigned,
                               "attempt to subtract with overflow");
            }

            impl $unsigned {
                strict_binary!(strict_add_signed, checked_add_signed, $signed,
                               "attempt to add with overflow");
                strict_binary!(strict_sub_signed, checked_sub_signed, $signed,
                               "attempt to subtract with overflow");

                pub const fn bit_width(self) -> u32 {
                    Self::BITS - self.leading_zeros()
                }

                pub const fn overflowing_sub_signed(self, rhs: $signed) -> (Self, bool) {
                    if rhs < 0 {
                        self.overflowing_add(rhs.unsigned_abs())
                    } else {
                        self.overflowing_sub(rhs as Self)
                    }
                }

                pub const fn wrapping_sub_signed(self, rhs: $signed) -> Self {
                    self.overflowing_sub_signed(rhs).0
                }

                pub const fn checked_sub_signed(self, rhs: $signed) -> Option<Self> {
                    let (value, overflow) = self.overflowing_sub_signed(rhs);
                    if overflow { None } else { Some(value) }
                }

                pub const fn saturating_sub_signed(self, rhs: $signed) -> Self {
                    let (value, overflow) = self.overflowing_sub_signed(rhs);
                    if !overflow {
                        value
                    } else if rhs < 0 {
                        Self::MAX
                    } else {
                        0
                    }
                }

                pub const fn checked_signed_diff(self, rhs: Self) -> Option<$signed> {
                    let difference = self.wrapping_sub(rhs) as $signed;
                    if (difference < 0) == (self < rhs) { Some(difference) } else { None }
                }

                pub fn carrying_add(self, rhs: Self, carry: bool) -> (Self, bool) {
                    let (sum, first) = self.overflowing_add(rhs);
                    let (sum, second) = sum.overflowing_add(carry as Self);
                    (sum, first || second)
                }

                pub fn borrowing_sub(self, rhs: Self, borrow: bool) -> (Self, bool) {
                    let (difference, first) = self.overflowing_sub(rhs);
                    let (difference, second) = difference.overflowing_sub(borrow as Self);
                    (difference, first || second)
                }

                pub fn carrying_mul(self, rhs: Self, carry: Self) -> (Self, Self) {
                    self.carrying_mul_add(rhs, carry, 0)
                }

                pub fn carrying_mul_add(self, rhs: Self, carry: Self, add: Self) -> (Self, Self) {
                    // Splitting each input into half-width words also works for
                    // u128, where there is no wider primitive product.
                    let half = Self::BITS / 2;
                    let mask = Self::MAX >> half;
                    let left_lo = self & mask;
                    let left_hi = self >> half;
                    let right_lo = rhs & mask;
                    let right_hi = rhs >> half;

                    let low_product = left_lo * right_lo;
                    let middle = left_hi * right_lo + (low_product >> half);
                    let upper_middle = left_lo * right_hi + (middle & mask);
                    let high = left_hi * right_hi + (middle >> half) + (upper_middle >> half);
                    let low = (upper_middle << half) | (low_product & mask);

                    let (low, carry_high) = low.overflowing_add(carry);
                    let (low, add_high) = low.overflowing_add(add);
                    (low, high + carry_high as Self + add_high as Self)
                }
            }
        )+
    };
}

signed_unsigned!(i8 => u8, i16 => u16, i32 => u32, i64 => u64, i128 => u128, isize => usize);
