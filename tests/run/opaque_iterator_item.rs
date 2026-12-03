fn views<'a>(items: &'a [&'a [u8]]) -> impl Iterator<Item = impl AsRef<[u8]> + 'a> + 'a {
    items.iter().copied()
}

fn optional() -> impl Iterator<Item = Option<impl std::fmt::Display>> {
    [Some(19_u8), None].into_iter()
}

fn main() {
    let a = [3, 5, 7];
    let b = [11, 13, 17];
    let data = [&a[..], &b[..]];
    for value in views(&data) {
        println!("{:?}", value.as_ref());
    }
    for value in optional().flatten() {
        println!("{value}");
    }
}
