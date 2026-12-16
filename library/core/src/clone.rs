//! Explicit duplication of values: `x.clone()`.

pub use crate::__derive_Clone as Clone;

/// Types whose values can be duplicated, perhaps at a cost:
/// `x.clone()` is a new value equal to `x`. `#[derive(Clone)]` on a
/// struct clones each of its fields.
#[lang = "clone"]
pub trait Clone: Sized {
    /// A duplicate of `self`.
    fn clone(&self) -> Self;

    /// Makes `self` a duplicate of `source`.
    fn clone_from(&mut self, source: &Self) {
        *self = source.clone()
    }
}

/// What `#[derive(Clone, Copy)]` names for each field, as its `clone` copies
/// the whole value: each field must still be `Clone`.
#[doc(hidden)]
pub struct AssertParamIsClone<T: Clone + ?Sized>(crate::marker::PhantomData<T>);

// The primitive types and raw pointers are `Copy`: cloning them copies
// them. Shared references duplicate the reference, regardless of
// whether the pointee itself can be cloned.

impl<T: ?Sized> Clone for &T {
    fn clone(&self) -> Self { *self }
}

impl Clone for i8 { fn clone(&self) -> i8 { *self } }
impl Clone for i16 { fn clone(&self) -> i16 { *self } }
impl Clone for i32 { fn clone(&self) -> i32 { *self } }
impl Clone for i64 { fn clone(&self) -> i64 { *self } }
impl Clone for i128 { fn clone(&self) -> i128 { *self } }
impl Clone for isize { fn clone(&self) -> isize { *self } }
impl Clone for u8 { fn clone(&self) -> u8 { *self } }
impl Clone for u16 { fn clone(&self) -> u16 { *self } }
impl Clone for u32 { fn clone(&self) -> u32 { *self } }
impl Clone for u64 { fn clone(&self) -> u64 { *self } }
impl Clone for u128 { fn clone(&self) -> u128 { *self } }
impl Clone for usize { fn clone(&self) -> usize { *self } }
impl Clone for bool { fn clone(&self) -> bool { *self } }
impl Clone for char { fn clone(&self) -> char { *self } }
impl Clone for () { fn clone(&self) -> () { () } }
impl<T: ?Sized> Clone for *const T { fn clone(&self) -> Self { *self } }
impl<T: ?Sized> Clone for *mut T { fn clone(&self) -> Self { *self } }
// Function items and pointers implement `Clone` through a compiler shim
// that copies them, independently of their arity and safety.

// Tuples clone each element.
impl<A: Clone> Clone for (A,) {
    fn clone(&self) -> Self {
        (self.0.clone(),)
    }
}
impl<A: Clone, B: Clone> Clone for (A, B) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone> Clone for (A, B, C) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone> Clone for (A, B, C, D) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone> Clone for (A, B, C, D, E) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone> Clone for (A, B, C, D, E, F) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone> Clone for (A, B, C, D, E, F, G) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone, H: Clone> Clone for (A, B, C, D, E, F, G, H) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone(), self.7.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone, H: Clone, I: Clone> Clone for (A, B, C, D, E, F, G, H, I) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone(), self.7.clone(), self.8.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone, H: Clone, I: Clone, J: Clone> Clone for (A, B, C, D, E, F, G, H, I, J) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone(), self.7.clone(), self.8.clone(), self.9.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone, H: Clone, I: Clone, J: Clone, K: Clone> Clone for (A, B, C, D, E, F, G, H, I, J, K) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone(), self.7.clone(), self.8.clone(), self.9.clone(), self.10.clone())
    }
}
impl<A: Clone, B: Clone, C: Clone, D: Clone, E: Clone, F: Clone, G: Clone, H: Clone, I: Clone, J: Clone, K: Clone, L: Clone> Clone for (A, B, C, D, E, F, G, H, I, J, K, L) {
    fn clone(&self) -> Self {
        (self.0.clone(), self.1.clone(), self.2.clone(), self.3.clone(), self.4.clone(), self.5.clone(), self.6.clone(), self.7.clone(), self.8.clone(), self.9.clone(), self.10.clone(), self.11.clone())
    }
}

macro_rules! extend_tuple_clone {
    ($($name:ident $idx:tt),+;) => {};
    ($($name:ident $idx:tt),+; $next:ident $next_idx:tt $(, $rest:ident $rest_idx:tt)*) => {
        impl<$($name: Clone,)+ $next: Clone> Clone for ($($name,)+ $next,) {
            fn clone(&self) -> Self {
                ($(self.$idx.clone(),)+ self.$next_idx.clone(),)
            }
        }

        impl<$($name: crate::marker::Copy,)+ $next: crate::marker::Copy> crate::marker::Copy
            for ($($name,)+ $next,) {}

        extend_tuple_clone!($($name $idx,)+ $next $next_idx; $($rest $rest_idx),*);
    };
}

extend_tuple_clone!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11; M 12, N 13, O 14, P 15);
