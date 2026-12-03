struct Value<T>(T);
struct Tagged<T>(T);

impl<T> Into<Result<Tagged<T>, ()>> for Value<T> {
    fn into(self) -> Result<Tagged<T>, ()> {
        Ok(Tagged(self.0))
    }
}

impl<T> Into<Result<(T,), ()>> for Value<T> {
    fn into(self) -> Result<(T,), ()> {
        Ok((self.0,))
    }
}

fn apply<F: FnOnce(u32) -> u32>(value: Value<F>) -> u32 {
    match value.into() {
        Ok((operation,)) => operation(40),
        Err(()) => 0,
    }
}

struct Stream<'a: 'b, 'b>(&'a str, &'b str);
struct First<'a>(&'a str);
struct Second<'a>(&'a str);

impl<'a: 'b, 'b> First<'a> {
    fn parse(input: &mut Stream<'a, 'b>) -> &'a str {
        input.0
    }
}

impl<'a: 'b, 'b> Second<'a> {
    fn parse(input: &mut Stream<'a, 'b>) -> &'a str {
        let _ = input.1;
        input.0.trim()
    }
}

fn parse<'a: 'b, 'b>(input: &mut Stream<'a, 'b>, first: bool) -> &'a str {
    let parser = match first {
        true => First::parse,
        false => Second::parse,
    };
    parser(input)
}

fn main() {
    println!("{}", apply(Value(|value| value + 2)));
    let left = String::from(" left ");
    let right = String::from("right");
    let mut stream = Stream(&left, &right);
    println!(
        "{:?} {:?}",
        parse(&mut stream, true),
        parse(&mut stream, false)
    );
}
