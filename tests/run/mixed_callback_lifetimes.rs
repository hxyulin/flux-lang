struct Input<'source, 'config>(&'source str, &'config usize);

fn parse<'source: 'config, 'config>(input: &mut Input<'source, 'config>) -> &'source str {
    let start = *input.1;
    input.0 = &input.0[start..];
    input.0
}

fn run<'source: 'config, 'config, F>(
    input: &mut Input<'source, 'config>,
    mut parser: F,
) -> &'source str
where
    F: for<'borrow> FnMut(&'borrow mut Input<'source, 'config>) -> &'source str,
{
    parser(input)
}

fn main() {
    let text = String::from("input");
    let step = 1;
    let mut input = Input(&text, &step);
    let parser = parse;
    println!("{} {}", run(&mut input, parser), run(&mut input, parser));
}
