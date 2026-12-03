use std::prelude::rust_2015::{assert_eq as check, file as source_file};
use std::prelude::rust_2018::vec as values;
use std::prelude::rust_2021::format as render;
use std::prelude::rust_2024::{assert as confirm, stringify as spelling, thread_local};

thread_local! { static BASE: usize = 3; }

fn main() {
    let total = BASE.with(|base| values![*base, 7usize].iter().sum::<usize>());
    check!(total, 10);
    confirm!(source_file!().ends_with("std_prelude_exports.rs"));
    println!("{}", render!("{}={total}", spelling!(total)));

    #[cfg(panic = "unwind")]
    {
        std::panic::set_hook(Box::new(|_| {}));
        let result = std::panic::catch_unwind(|| std::prelude::v1::panic!("a prelude panic"));
        confirm!(result.is_err());
        let result = std::panic::catch_unwind(|| std::panic!("a standard library panic"));
        confirm!(result.is_err());
    }
}
