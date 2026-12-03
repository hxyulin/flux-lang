struct Input<'text, 'state> {
    text: &'text str,
    cursor: &'state mut usize,
}

fn token<'text: 'state, 'state>(input: &mut Input<'text, 'state>) -> &'text str {
    *input.cursor += 1;
    input.text
}

fn apply<'text: 'state, 'state>(
    input: &mut Input<'text, 'state>,
    callback: fn(&mut Input<'text, 'state>) -> &'text str,
) -> &'text str {
    callback(input)
}

fn parse<'text: 'state, 'state>(input: &mut Input<'text, 'state>) -> &'text str {
    apply(input, token)
}

fn main() {
    let source = String::from("token");
    let mut cursor = 0;
    let value = parse(&mut Input {
        text: &source,
        cursor: &mut cursor,
    });
    assert_eq!(cursor, 1);
    println!("{value}");
}
