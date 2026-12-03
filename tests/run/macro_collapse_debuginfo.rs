#[collapse_debuginfo(external)]
macro_rules! doubled {
    ($value:expr) => {
        $value * 2
    };
}

fn main() {
    assert_eq!(doubled!(21), 42);
    println!("{}", doubled!(11 + 10));
}
