// Callbacks whose parameters are trait objects or function pointers, and
// trait constants whose types have bounded parameters.

type Bytes<'a> = Box<dyn Iterator<Item = &'a u8> + 'a>;

fn objects<F>(f: F) -> usize
where
    F: for<'a, 'b> Fn(Bytes<'a>, &'b str) -> &'b str,
{
    f(Box::new([1u8, 2].iter()), "objects").len()
}

fn pointers<F>(f: F) -> u8
where
    F: for<'a> Fn(fn(&u8) -> &u8, &'a u8) -> &'a u8,
{
    *f(|x| x, &7)
}

trait Show {
    fn show(&self) -> usize;
}

impl Show for &str {
    fn show(&self) -> usize {
        self.len()
    }
}

struct Label<T: Show>(T);

trait Named {
    type Name: Show;
    const NAME: Label<Self::Name>;
}

struct Short;

impl Named for Short {
    type Name = &'static str;
    const NAME: Label<&'static str> = Label("short");
}

fn main() {
    println!("{}", objects(|bytes, s| &s[bytes.count()..]));
    println!("{}", pointers(|f, x| f(x)));
    println!("{}", Short::NAME.0.show());
}
