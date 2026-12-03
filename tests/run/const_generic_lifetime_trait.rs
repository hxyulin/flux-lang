trait Parse<'input, const VERSION: u8, const OWNED: bool> {
    type Output;

    fn parse(input: &'input str) -> Self::Output;
}

impl<'input> Parse<'input, 1, false> for () {
    type Output = &'input str;

    fn parse(input: &'input str) -> Self::Output {
        input
    }
}

fn parse<'input, const VERSION: u8>(
    input: &'input str,
) -> <() as Parse<'input, VERSION, false>>::Output
where
    (): Parse<'input, VERSION, false>,
{
    <() as Parse<'input, VERSION, false>>::parse(input)
}

fn main() {
    let input = String::from("value");
    println!("{}", parse::<1>(&input));
}
