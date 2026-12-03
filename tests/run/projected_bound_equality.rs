trait Stream {
    type Range;
    type Error;
}

trait ParseError<R> {
    fn length(range: R) -> usize;
}

struct Input;
struct Error;

impl Stream for Input {
    type Range = &'static [u8];
    type Error = Error;
}

impl ParseError<&[u8]> for Error {
    fn length(range: &[u8]) -> usize {
        range.len()
    }
}

fn parse<'a, S>(input: &'a [u8]) -> Result<usize, S::Error>
where
    S::Error: ParseError<S::Range>,
    S: Stream<Range = &'a [u8]>,
{
    Ok(S::Error::length(input))
}

fn main() {
    if let Ok(length) = parse::<Input>(&[0; 42]) {
        println!("{length}");
    }
}
