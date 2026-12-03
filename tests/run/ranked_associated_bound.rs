trait Source {
    type Item<'a>;
}

struct Text;
impl Source for Text {
    type Item<'a> = Option<&'a str>;
}

fn first<'a, E: for<'any> Source<Item<'any>: Default>>(_: &'a E) -> E::Item<'a> {
    <E::Item<'a> as Default>::default()
}

fn main() {
    assert_eq!(first(&Text), None);
    println!("47");
}
