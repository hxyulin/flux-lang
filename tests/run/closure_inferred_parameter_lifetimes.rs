struct Input<'text, 'state> {
    text: &'text str,
    cursor: &'state mut usize,
}

trait Parser<I, O> {
    fn parse(&mut self, input: &mut I) -> O;
}

impl<I, O, F: FnMut(&mut I) -> O> Parser<I, O> for F {
    fn parse(&mut self, input: &mut I) -> O {
        self(input)
    }
}

fn adapt<I, O>(parser: impl Parser<I, O>) -> impl Parser<I, O> {
    parser
}

fn parsed<'text: 'state, 'state>(
    input: &mut Input<'text, 'state>,
    parser: fn(&mut Input<'text, 'state>) -> &'text str,
) -> &'text str {
    let mut next = adapt(|input: &mut _| {
        let mut parser = adapt(parser);
        parser.parse(input)
    });
    next.parse(input)
}

fn main() {
    let word = String::from("left");
    let mut cursor = 0;
    let result = parsed(
        &mut Input {
            text: &word,
            cursor: &mut cursor,
        },
        |input| {
            *input.cursor += 1;
            input.text
        },
    );
    assert_eq!(cursor, 1);
    println!("{result}");
}
