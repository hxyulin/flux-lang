fn parse(input: Result<&str, ()>) -> usize {
    match input {
        Ok(text) => {
            let value = text.parse().unwrap_or_else(|error| {
                panic!("could not parse {text}: {error}");
            });
            assert!(value > 0);
            value
        }
        Err(()) => 1,
    }
}

fn main() {
    println!("{} {}", parse(Ok("8")), parse(Err(())));
}
