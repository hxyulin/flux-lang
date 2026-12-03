struct Value<'a, 'b>(&'a str, &'b &'a str);

impl<'a, 'b> Value<'a, 'b> {
    fn inherit(self, other: &Self) -> Self {
        Value(self.0, other.1)
    }
}

fn fresh() -> Value<'static, 'static> {
    Value("fresh", &"static")
}

type Factory = for<'a, 'b> fn(&Value<'a, 'b>) -> Value<'a, 'b>;

fn factory() -> Factory {
    (|value| fresh().inherit(value)) as Factory
}

fn main() {
    let storage = String::from("borrowed");
    let borrowed = storage.as_str();
    let result = factory()(&Value(borrowed, &borrowed));
    assert_eq!(result.0, "fresh");
    assert_eq!(*result.1, "borrowed");
    println!("{} {}", result.0, result.1);
}
