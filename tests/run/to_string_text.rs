//! `to_string` of text copies it, also behind references, and other values
//! print as `{}` does.
use std::borrow::Cow;
use std::fmt;

struct Wrapper<T>(T);

impl<T: fmt::Display> fmt::Display for Wrapper<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{:>4}>", self.0)
    }
}

fn check(value: &dyn fmt::Display) {
    let text = value.to_string();
    assert_eq!(text, format!("{value}"));
    println!("{text:?} {}", text.len());
}

fn main() {
    let (text, owned) = ("text \u{e9}", String::from("owned"));
    println!("{:?} {:?} {:?}", text.to_string(), (&text).to_string(), (&&text).to_string());
    println!("{:?} {:?} {:?}", owned.to_string(), (&owned).to_string(), "".to_string());
    println!("{} {} {}", text.to_string().capacity(), owned.to_string().capacity(), "".to_string().capacity());
    println!("{:?} {:?}", Cow::Borrowed("borrowed").to_string(), Box::<str>::from("boxed").to_string());
    for value in [&1u8 as &dyn fmt::Display, &-5i64, &u128::MAX, &i128::MIN, &1.5f64, &true, &false, &'\u{1f600}', &text, &owned,
        &format_args!("{}-{}", 1, "two"), &format_args!("plain"), &Wrapper("x"), &Wrapper(12), &&&Wrapper('c'), &Cow::Borrowed("cow")] {
        check(value);
    }
}
