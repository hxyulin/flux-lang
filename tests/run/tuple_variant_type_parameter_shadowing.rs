struct Packed(u32);

fn tuple_struct<Packed>(value: self::Packed, _: Packed) -> u32 {
    let Packed(number) = value;
    number
}

enum Repr<T> {
    Packed(T),
}

fn tuple_variant<Packed>(value: Repr<Packed>) -> Packed {
    use Repr::Packed;
    let Packed(inner) = value;
    inner
}

fn main() {
    println!(
        "{} {}",
        tuple_struct(Packed(7), ()),
        tuple_variant(Repr::Packed(42))
    );
}
