use std::boxed::Box;
use std::default::Default as DefaultValue;
use std::fmt::Debug as DebugValue;
use std::prelude::rust_2024::Hash as HashValue;
use std::{clone::Clone as CloneValue, cmp::PartialEq as CompareValue};

#[derive(DefaultValue, DebugValue, HashValue, CloneValue, CompareValue, ::std::cmp::Eq)]
struct Value {
    number: u32,
    label: String,
}

mod shadowed_name {
    use std::default::Default as Clone;

    #[derive(Clone)]
    pub struct FromImportedMacro(pub u32);
}

use std::prelude::v1::derive as apply_derives;

#[apply_derives(std::fmt::Debug, std::marker::Copy, std::clone::Clone)]
struct Marker(u8);

fn main() {
    let value = Value::default();
    let duplicate = value.clone();
    assert_eq!(duplicate, value);
    assert_eq!(format!("{value:?}"), "Value { number: 0, label: \"\" }");
    assert!(std::collections::HashSet::from([value]).contains(&duplicate));
    assert_eq!(shadowed_name::FromImportedMacro::default().0, 0);
    let marker = Marker(17);
    let copied = Box::new(marker);
    assert_eq!(marker.0, copied.0);
    println!("aliased and qualified derive macros");
}
