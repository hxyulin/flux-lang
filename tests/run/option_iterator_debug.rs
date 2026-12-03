fn main() {
    let mut input = Some(17).into_iter();
    println!("{input:?} {input:#?}");
    assert_eq!(input.next_back(), Some(17));
    println!("{input:?}");
}
