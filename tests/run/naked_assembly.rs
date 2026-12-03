use std::arch::naked_asm as body;

const BASE: u32 = 5;
static VALUE: u32 = 40;

extern "C" fn double(value: u32) -> u32 {
    value * 2
}

#[unsafe(naked)]
extern "C" fn add<const N: u32>(_: u32) -> u32 {
    body!(
        "add w0, w0, #{step}",
        "add w0, w0, #{}",
        "b {next}",
        const N,
        step = const BASE + 1,
        next = sym double,
    );
}

#[unsafe(naked)]
extern "C" fn read() -> u32 {
    body!(
        "adrp x0, {value}@PAGE",
        "ldr w0, [x0, {value}@PAGEOFF]",
        "ret",
        value = sym VALUE,
    )
}

#[unsafe(naked)]
extern "C" fn identity(_: u32) -> u32 {
    body!("ret", options(raw))
}

fn main() {
    let indirect: extern "C" fn(u32) -> u32 = add::<7>;
    println!("{} {} {}", indirect(read()), add::<2>(8), identity(17));
}
