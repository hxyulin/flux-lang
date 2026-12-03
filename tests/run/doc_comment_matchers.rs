macro_rules! scan {
    (#[doc = r" text"] fn $name:ident() {}) => {
        const $name: u8 = 7;
    };
    (#[doc = " text"] fn $name:ident() {}) => {
        const $name: u8 = 11;
    };
    (#[doc = r#" text with \"quotes\" and #"#] fn $name:ident() {}) => {
        const $name: u8 = 17;
    };
    (#[doc = r##" text with a quote then hash: "#"##] fn $name:ident() {}) => {
        const $name: u8 = 23;
    };
    (#[doc = r" text with # hashes"] fn $name:ident() {}) => {
        const $name: u8 = 29;
    };
    (#![doc = r" inner"] fn $name:ident() {}) => {
        const $name: u8 = 31;
    };
    (#[doc = $value:literal] fn $name:ident() {}) => {
        const $name: u8 = 97;
    };
}
scan!(
    /// text
    fn RAW() {}
);
scan!(
    #[doc = " text"]
    fn COOKED() {}
);
scan!(
    /// text with \"quotes\" and #
    fn QUOTED() {}
);
scan!(
    /// text with a quote then hash: "#
    fn HASH_AFTER_QUOTE() {}
);
scan!(
    /** text with # hashes*/
    fn HASH() {}
);
scan!(//! inner
fn INNER() {});
fn main() {
    println!("{RAW} {COOKED} {QUOTED} {HASH_AFTER_QUOTE} {HASH} {INNER}");
}
