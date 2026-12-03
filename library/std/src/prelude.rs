//! Public standard-library preludes for each Rust edition.

// Keep the macro namespaces while shadowing the modules of the same name.
mod macros {
    mod panic {}
    mod vec {}

    pub use crate::alloc_crate::*;
    pub use core::*;
}

pub mod v1 {
    pub use super::macros::{panic, vec};
    pub use crate::alloc_crate::prelude::v1::*;
    pub use crate::{
        assert, assert_eq, assert_ne, cfg, cfg_select, column, compile_error, concat, dbg,
        debug_assert, debug_assert_eq, debug_assert_ne, eprint, eprintln, file, format,
        format_args, include, include_bytes, include_str, is_x86_feature_detected, line, matches,
        module_path, option_env, print, println, stringify, thread_local, todo, r#try,
        unimplemented, unreachable, write, writeln,
    };
    pub use core::derive;
    pub use core::env;
    pub use core::prelude::v1::{global_allocator, test};
}

pub mod rust_2015 {
    pub use super::v1::*;
}

pub mod rust_2018 {
    pub use super::v1::*;
}

pub mod rust_2021 {
    pub use super::v1::*;
    pub use core::convert::{TryFrom, TryInto};
    pub use core::iter::FromIterator;
}

pub mod rust_2024 {
    pub use super::rust_2021::*;
    pub use core::future::{Future, IntoFuture};
}
