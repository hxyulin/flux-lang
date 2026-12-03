//! `bool`'s methods.

use crate::ops::FnOnce;
use crate::option::Option::{self, None, Some};
use crate::result::Result::{self, Err, Ok};

impl bool {
    /// `Some(t)` if it is `true`, else `None`; `t` is evaluated either
    /// way.
    pub fn then_some<T>(self, t: T) -> Option<T> {
        if self { Some(t) } else { None }
    }

    /// `Some(f())` if it is `true`, else `None`, without calling `f`.
    pub fn then<T, F: FnOnce() -> T>(self, f: F) -> Option<T> {
        if self { Some(f()) } else { None }
    }

    /// Returns `Ok(())` for `true` or the supplied error for `false`.
    pub fn ok_or<E>(self, err: E) -> Result<(), E> {
        if self { Ok(()) } else { Err(err) }
    }

    /// Constructs an error only for `false`.
    pub fn ok_or_else<E, F: FnOnce() -> E>(self, err: F) -> Result<(), E> {
        if self { Ok(()) } else { Err(err()) }
    }

    /// Flips the boolean in place.
    pub const fn toggle(&mut self) {
        *self = !*self;
    }
}
