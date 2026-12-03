use std::fmt::Display;

fn choose(
    first: Option<Box<dyn Display>>,
    fallback: bool,
) -> Result<(Box<dyn Display>, bool), ()> {
    let pair = if let Some(first) = first {
        (first, true)
    } else {
        let other = Box::new(7u32) as Box<_>;
        if fallback {
            (other, false)
        } else {
            return Err(());
        }
    };
    Ok(pair)
}

fn main() {
    let (value, flag) = choose(Some(Box::new("ready")), false).unwrap();
    println!("{value} {flag}");
    let (value, flag) = choose(None, true).unwrap();
    println!("{value} {flag}");
    assert!(choose(None, false).is_err());
}
