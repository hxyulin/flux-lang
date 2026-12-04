// `include!` strips a byte order mark and a shebang line, as `mod` does.
include!("support/included_headers/bom.rs");
include!("support/included_headers/shebang.rs");

fn main() {
    let value = include!("support/included_headers/expression.rs");
    println!("{} {} {value}", from_bom(), from_shebang());
}
