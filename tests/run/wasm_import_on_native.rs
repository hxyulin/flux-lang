#[link(wasm_import_module = "host")]
unsafe extern "C" {
    fn abs(value: i32) -> i32;
}

fn main() {
    // SAFETY: -42 is representable and its absolute value fits in i32.
    println!("{}", unsafe { abs(-42) });
}
