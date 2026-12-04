//! Imports that shadow names their modules get from elsewhere, whatever
//! the order they resolve in.

/// A named import replaces a module of the same name from a glob or an
/// extern crate, also for the imports before it.
mod paths {
    mod a {
        pub mod util {
            pub fn helper() -> i32 {
                1
            }
        }
    }
    mod b {
        pub mod util {
            pub fn helper() -> i32 {
                2
            }
        }
    }
    mod facade {
        pub use super::inner::util;
    }
    mod inner {
        pub use super::b::util;
    }
    mod shim {
        pub mod std {
            pub mod cmp {
                pub fn max(a: i32, b: i32) -> i32 {
                    40 + a + b
                }
            }
        }
    }
    #[allow(unused_imports)]
    use a::*;
    use facade::util;
    use shim::std;
    use std::cmp::max;
    use util::helper;

    pub fn values() -> (i32, i32) {
        (helper(), max(1, 2))
    }
}

/// So does one of a value from a glob, for `self::` paths.
mod values {
    mod a {
        pub fn f() -> i32 {
            1
        }
    }
    mod c {
        pub use super::d::f;
    }
    mod d {
        pub fn f() -> i32 {
            2
        }
    }
    #[allow(unused_imports)]
    use a::*;
    use c::f;
    use self::f as g;

    pub fn values() -> (i32, i32) {
        (f(), g())
    }
}

/// And a glob of the module sees only the import.
mod globs {
    mod a {
        #[allow(dead_code)]
        pub struct X;
        #[allow(dead_code)]
        pub struct Y {
            pub value: i32,
        }
    }
    mod types {
        pub struct X(pub i32);
        pub use super::late::Y;
    }
    mod late {
        pub use super::later::Y;
    }
    mod later {
        pub struct Y {
            pub value: i64,
        }
    }
    mod k {
        pub use super::types::*;
        #[allow(non_snake_case)]
        pub fn Y() -> i64 {
            5
        }
    }
    mod m {
        #[allow(unused_imports)]
        pub use super::a::*;
        pub use super::k::{X, Y};
    }
    mod n {
        pub use super::m::*;
    }

    pub fn values() -> (i32, i64) {
        let y: n::Y = n::Y { value: n::Y() };
        (n::X(3).0, y.value)
    }
}

/// Two globs of one item make it as visible as the more visible one does.
mod visibility {
    mod types {
        pub struct T(pub i32);
    }
    #[allow(unused_imports)]
    use types::*;
    mod m {
        #[allow(unused_imports)]
        use super::*;
        pub use super::types::*;

        pub fn make() -> T {
            T(4)
        }
    }

    pub fn value() -> i32 {
        let t: m::T = m::make();
        t.0
    }
}

/// `use path::{}` imports a trait's methods without a name for it.
mod empty_list {
    mod a {
        pub trait Triple {
            fn triple(&self) -> i32;
        }
        impl Triple for i32 {
            fn triple(&self) -> i32 {
                self * 3
            }
        }
    }
    use a::Triple::{};

    pub fn value() -> i32 {
        5.triple()
    }
}

fn main() {
    println!("{:?} {:?}", paths::values(), values::values());
    println!("{:?} {}", globs::values(), visibility::value());
    println!("{}", empty_list::value());
}
