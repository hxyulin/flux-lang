trait Value<T> {
    fn value(&self) -> T;
}

trait StaticValue: Value<&'static u32> {}

struct Holder;

impl Value<&'static u32> for Holder {
    fn value(&self) -> &'static u32 {
        &47
    }
}

impl StaticValue for Holder {}

fn read(source: impl StaticValue) -> &'static u32 {
    source.value()
}

fn main() {
    println!("{}", read(Holder));
}
