trait Data: 'static {
    type Name;
}

trait Parser<'i> {
    type Data: Data;

    fn for_name(&self, name: &<Self::Data as Data>::Name) -> u32;
}

fn parse<'i, T: Parser<'i, Data = D>, D: Data>(parser: &T, name: D::Name) -> u32 {
    parser.for_name(&name)
}

struct Numbers;

impl Data for Numbers {
    type Name = u32;
}

struct Add<'i>(&'i u32);

impl<'i> Parser<'i> for Add<'i> {
    type Data = Numbers;

    fn for_name(&self, name: &u32) -> u32 {
        *self.0 + *name
    }
}

fn main() {
    let increment = 5;
    println!("{}", parse(&Add(&increment), 13));
}
