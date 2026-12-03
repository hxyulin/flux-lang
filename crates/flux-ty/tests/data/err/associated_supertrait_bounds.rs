trait Base {
    type Item;
}

trait Output {
    type Value;
}

trait HasByte: Base<Item: Output<Value = u8>> {}

struct Missing;
impl Base for Missing {
    type Item = u8;
}
impl HasByte for Missing {}

struct Entry;
impl Output for Entry {
    type Value = u16;
}

struct Wrong;
impl Base for Wrong {
    type Item = Entry;
}
impl HasByte for Wrong {}

fn main() {}
