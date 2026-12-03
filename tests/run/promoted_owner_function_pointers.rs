struct Descriptor<'a>(&'a str);

impl<'a> Descriptor<'a> {
    fn first() -> Self {
        Descriptor("first")
    }

    fn second() -> Self {
        Descriptor("second")
    }
}

fn descriptors() -> &'static [fn() -> Descriptor<'static>] {
    &[Descriptor::first, Descriptor::second]
}

fn main() {
    let constructors = descriptors();
    assert_eq!(constructors[0]().0, "first");
    assert_eq!(constructors[1]().0, "second");
    println!("{} {}", constructors[0]().0, constructors[1]().0);
}
