fn parse(value: Option<u32>) -> Result<u32, &'static str> {
    let Some(value) = value else { Err("missing")? };
    Ok(value + 1)
}

fn main() {
    assert_eq!(parse(None), Err("missing"));
    println!("{}", parse(Some(41)).unwrap());
}
