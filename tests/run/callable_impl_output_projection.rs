use std::marker::PhantomData;

trait Input {
    type Error;
}

impl Input for &str {
    type Error = ();
}

type ParseResult<I, O> = Result<O, <I as Input>::Error>;

trait Parser<I: Input> {
    type Output;

    fn read(&mut self, input: &mut I) -> ParseResult<I, Self::Output>;

    fn parse(&mut self, input: &mut I) -> ParseResult<I, Self::Output> {
        self.read(input)
    }
}

struct FnParser<I, F>(F, PhantomData<fn(I) -> I>);

fn parser<I: Input, O, F: FnMut(&mut I) -> ParseResult<I, O>>(read: F) -> FnParser<I, F> {
    FnParser(read, PhantomData)
}

impl<I: Input, O, F: FnMut(&mut I) -> ParseResult<I, O>> Parser<I> for FnParser<I, F> {
    type Output = O;

    fn read(&mut self, input: &mut I) -> ParseResult<I, O> {
        (self.0)(input)
    }
}

fn read<I: Input>(_: &mut I) -> ParseResult<I, u32> {
    Ok(42)
}

fn main() {
    let mut input = "";
    println!("{}", parser(read).parse(&mut input).unwrap());
}
