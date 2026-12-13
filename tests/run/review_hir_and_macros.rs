// End-to-end checks for HIR lowering and macro expansion fixes:
// - `(_) = side_effect()` and unit struct destructuring assignments
// - labeled `const` blocks
// - `concat!` with float literals containing underscores and type suffixes
// - eager local macro inside `concat!(local_macro!())`
// - `#[macro_export(local_inner_macros)]` defining a nested `macro_rules!`
// - range pattern with leading `::` path
// - `move || packed.copy_field` closure capture

use core::cell::Cell;

#[derive(Debug, PartialEq, Eq)]
struct Unit;

fn side_effect(counter: &Cell<u32>, delta: u32) -> u32 {
    let next = counter.get() + delta;
    counter.set(next);
    next
}

fn make_unit(counter: &Cell<u32>, delta: u32) -> Unit {
    counter.set(counter.get() + delta);
    Unit
}

#[macro_export]
macro_rules! inner_helper {
    ($x:expr) => {
        ($x) * 3 + 1
    };
}

#[macro_export(local_inner_macros)]
macro_rules! define_nested_macro {
    ($name:ident, $val:expr) => {
        macro_rules! $name {
            () => {
                inner_helper!($val)
            };
        }
    };
}

define_nested_macro!(generated_calc, 13);

const LABELED_CONST_ITEM: i32 = 'blk: {
    let mut acc = 10;
    if acc > 5 {
        acc += 32;
        break 'blk acc;
    }
    0
};

#[repr(packed)]
struct PackedNonCopy {
    _tag: String,
    big: u64,
    pair: (u16, u32),
}

fn classify_char(c: char) -> &'static str {
    match c {
        'a'..='z' => "lower",
        'A'..=::core::char::MAX => "upper_or_high",
        _ => "other",
    }
}

#[allow(deprecated)]
fn classify_u8(b: u8) -> &'static str {
    match b {
        0..=9 => "small",
        10..=::core::u8::MAX => "rest",
    }
}

fn main() {
    // 1. `(_) = side_effect()` and unit struct destructuring assignments.
    let counter = Cell::new(0u32);
    (_) = side_effect(&counter, 5);
    Unit = Unit;
    Unit = make_unit(&counter, 10);
    let x;
    (Unit, x) = (Unit, 7);
    let y;
    (Unit, (_, y)) = (make_unit(&counter, 2), (side_effect(&counter, 3), 99));
    println!("assign {} {} {}", counter.get(), x, y);

    // 2. Labeled const blocks.
    let inline_const = const {
        'inner: {
            let v = 20 + 22;
            if v == 42 {
                break 'inner v;
            }
            -1
        }
    };
    println!("const {} {}", LABELED_CONST_ITEM, inline_const);

    // 3. `concat!` with float literals containing underscores and type suffixes.
    let floats = concat!(1_000.5, "|", 1.0_f32, "|", 2_500.25_f64);
    println!("floats {floats}");

    // 4. Eager local macro inside `concat!(local_macro!())`.
    macro_rules! local_piece {
        () => {
            "local"
        };
        ($lit:literal) => {
            $lit
        };
    }
    let eager = concat!(
        local_piece!(),
        ":",
        local_piece!(42),
        ":",
        local_piece!(1_234.5_f32)
    );
    println!("eager {eager}");

    // 5. `#[macro_export(local_inner_macros)]` defining a nested `macro_rules!`.
    println!("nested {}", generated_calc!());

    // 6. Range patterns with leading `::` path.
    println!(
        "ranges {} {} {} {}",
        classify_char('m'),
        classify_char('Z'),
        classify_u8(5),
        classify_u8(255)
    );

    // 7. `move || packed.copy_field` closure capture.
    let packed1 = PackedNonCopy {
        _tag: String::from("a"),
        big: 0x0001_0002_0003_0004,
        pair: (11, 22),
    };
    let read_big = move || packed1.big;
    let packed2 = PackedNonCopy {
        _tag: String::from("b"),
        big: 7,
        pair: (11, 22),
    };
    let read_pair = move || (packed2.pair.0 as u64) + (packed2.pair.1 as u64);
    println!("packed {} {}", read_big(), read_pair());
}
