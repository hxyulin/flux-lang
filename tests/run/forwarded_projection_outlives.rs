trait Reader<'source> {
    fn read(&mut self) -> &'source str;
}

trait Decoder<'source> {
    type Borrow: Reader<'source>;

    fn reader(&mut self) -> &mut Self::Borrow;
}

impl<'source, T: Decoder<'source>> Decoder<'source> for &mut T {
    type Borrow = T::Borrow;

    fn reader(&mut self) -> &mut Self::Borrow {
        T::reader(self)
    }
}

struct Context<D>(D);

impl<'source, D: Decoder<'source>> Decoder<'source> for Context<D> {
    type Borrow = D::Borrow;

    fn reader(&mut self) -> &mut Self::Borrow {
        self.0.reader()
    }
}

struct StringReader<'source>(&'source str);

impl<'source> Reader<'source> for StringReader<'source> {
    fn read(&mut self) -> &'source str {
        self.0
    }
}

struct StringDecoder<'source>(StringReader<'source>);

impl<'source> Decoder<'source> for StringDecoder<'source> {
    type Borrow = StringReader<'source>;

    fn reader(&mut self) -> &mut Self::Borrow {
        &mut self.0
    }
}

fn main() {
    let text = String::from("text");
    let mut input = StringDecoder(StringReader(&text));
    let mut reference = &mut input;
    let mut outer = Context(&mut reference);
    println!("{}", outer.reader().read());
}
