struct State<'a> { _source: &'a u32 }

trait Supply {
    type Item<'a>;
}

impl Supply for State<'static> {
    type Item<'a> = &'a u32;
}

type Supplied<'a, T> = <T as Supply>::Item<'a>;

trait Provider {
    type Param: Supply;
}

trait Read: Provider {
    fn read(value: &Supplied<Self::Param>) -> u32;
}

struct Reader;

impl Provider for Reader {
    type Param = State<'static>;
}

impl Read for Reader {
    fn read(value: &Supplied<Self::Param>) -> u32 {
        **value
    }
}

fn main() {
    let data = 17;
    println!("{}", Reader::read(&&data));
}
