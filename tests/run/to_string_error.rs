//! `to_string` panics when `Display::fmt` returns an error, and `write!`
//! passes the error on.
use std::fmt;
use std::fmt::Write;

struct Failing;

impl fmt::Display for Failing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("part")?;
        Err(fmt::Error)
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| println!("panic: {:?}", info.payload_as_str())));
    let mut text = String::new();
    println!("{:?} {text:?}", write!(text, "{Failing}"));
    #[cfg(panic = "unwind")]
    {
        println!("{:?}", std::panic::catch_unwind(|| (&Failing).to_string()).is_err());
        println!("{:?}", std::panic::catch_unwind(|| format!("{Failing}")).is_err());
    }
    println!("{}", Failing.to_string());
}
