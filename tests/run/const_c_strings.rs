use std::ffi::CStr;

const GREETING: &CStr = c"héllo\xff";
static RAW: &CStr = cr#"path\quote"#;
const LENGTH: usize = GREETING.to_bytes_with_nul().len();
const EMPTY: &CStr = c"";
const NO_NUL: &[u8] = GREETING.to_bytes();
const COUNT: usize = GREETING.count_bytes();
const IS_EMPTY: bool = EMPTY.is_empty();
const UTF8: &str = match c"valid".to_str() {
    Ok(text) => text,
    Err(_) => panic!("valid UTF-8"),
};

fn main() {
    println!("{NO_NUL:?} {COUNT} {IS_EMPTY} {UTF8}");
    println!(
        "{LENGTH} {:?} {:?} {:?}",
        GREETING.to_bytes_with_nul(),
        RAW.to_bytes(),
        EMPTY.to_bytes_with_nul()
    );
}
