//! `#[track_caller]`: a function marked with it reports where it was
//! called, through other marked functions, in `Location::caller()` and
//! in the panics of `unwrap` and friends it calls.

use core::panic::Location;

#[track_caller]
fn here() -> &'static Location<'static> {
    Location::caller()
}

#[track_caller]
fn outer() -> &'static Location<'static> {
    here()
}

fn not_tracked() -> &'static Location<'static> {
    here()
}

#[track_caller]
fn first(values: &[Option<u32>]) -> u32 {
    values[0].unwrap() + checked(values)
}

#[track_caller]
fn checked(values: &[Option<u32>]) -> u32 {
    values[1].expect("the second value")
}

// Taking a function's address leaves its direct calls located at the caller.
#[track_caller]
fn hooked(name: &str) {
    println!("{name} {}", Location::caller());
}

static HOOK: fn(&str) = hooked;

struct Hooks;

impl Hooks {
    #[track_caller]
    pub fn hook() -> u32 {
        Location::caller().line()
    }
}

/// A trait method's attribute is its implementations' too.
trait Tracked {
    #[track_caller]
    fn declared(&self) -> u32;
    #[track_caller]
    fn provided(&self) -> u32 {
        0
    }
}

struct S;

impl Tracked for S {
    fn declared(&self) -> u32 {
        Location::caller().line()
    }
    fn provided(&self) -> u32 {
        Location::caller().line()
    }
}

fn generic<T: Tracked>(x: &T) -> u32 {
    x.declared()
}

fn main() {
    HOOK("pointer");
    hooked("direct");
    let local: fn() -> &'static Location<'static> = outer;
    println!("{} {}", local(), outer());
    let method: fn() -> u32 = Hooks::hook;
    println!("{} {}", method(), Hooks::hook());
    println!("{} {}", S.declared(), S.provided());
    println!("{} {}", <S as Tracked>::declared(&S), generic(&S));
    let l = here();
    println!("{}:{}:{}", l.file(), l.line(), l.column());
    println!("{}", outer());
    println!("{}", not_tracked());
    println!("{:?}", Location::caller().line());
    let values = [Some(1), Some(2)];
    println!("{}", first(&values));
    let values = [Some(1), None];
    println!("{}", first(
        &values,
    ));
}
