use std::fmt;
impl fmt::Debug for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unresolved")
    }
}
fn debug<T: fmt::Debug>(value: T) {
    println!("{value:?}");
}
fn main() {
    debug(17u32);
}
