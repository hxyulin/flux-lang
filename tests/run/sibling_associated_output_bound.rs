struct Token<'a>(&'a u32);
struct Row<'a>(&'a u32);

trait Inspect<T> {
    fn number(self) -> T;
}

impl Inspect<u32> for Row<'_> {
    fn number(self) -> u32 {
        *self.0
    }
}

trait Convert<'a> {
    type Target;
    type Output: Inspect<Self::Target>;

    fn convert(self, token: Token<'a>) -> Result<Self::Output, ()>;
}

struct Reader;

impl<'a> Convert<'a> for Reader {
    type Target = u32;
    type Output = Row<'a>;

    fn convert(self, token: Token<'a>) -> Result<Self::Output, ()> {
        Ok(Row(token.0))
    }
}

fn read<'a, T: Convert<'a>>(reader: T, token: Token<'a>) -> Result<T::Target, ()> {
    reader.convert(token).map(Inspect::number)
}

fn main() {
    let value = 42;
    println!("{}", read(Reader, Token(&value)).unwrap());
}
