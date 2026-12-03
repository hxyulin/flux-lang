struct Ref<'a> {
    value: &'a u32,
}

trait Factory {
    type Product<'unused, 'a>;

    fn make<'a>(value: &'a u32) -> Self::Product<'static, 'a>;
}

struct Make;

impl Factory for Make {
    type Product<'unused, 'a> = Ref<'a>;

    fn make<'a>(value: &'a u32) -> Self::Product<'static, 'a> {
        Self::Product::<'static, 'a> { value }
    }
}

fn main() {
    let value = 42;
    let product = Make::make(&value);
    println!("{}", product.value);
}
