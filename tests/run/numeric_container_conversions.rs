use std::collections::VecDeque;
use std::num::{NonZero, Wrapping};

fn main() {
    let source = NonZero::new(47usize).unwrap();
    assert_eq!(NonZero::<u32>::try_from(source).unwrap().get(), 47);
    let signed = NonZero::new(-7i64).unwrap();
    assert_eq!(NonZero::<i8>::try_from(signed).unwrap().get(), -7);
    assert!(NonZero::<u8>::try_from(signed).is_err());
    let too_large = NonZero::new(200usize).unwrap();
    assert!(NonZero::<i8>::try_from(too_large).is_err());

    let mut total = Wrapping(u32::MAX);
    total += &Wrapping(19);
    let doubled = &total * &Wrapping(2);
    let result = doubled - &Wrapping(7);

    let owned = [String::from("ink"), String::from("paper")];
    let (left, right) = <(_, _)>::from(owned);
    let words: [String; 2] = (right, left).into();
    assert_eq!(words, ["paper", "ink"]);
    let values: [u32; 12] = (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12).into();
    assert_eq!(values[11], 12);

    let mut deque = VecDeque::with_capacity(4);
    deque.push_back(String::from("one"));
    deque.push_front(String::from("zero"));
    deque.push_back(String::from("two"));
    assert!(deque == ["zero", "one", "two"]);
    assert!(deque == &["zero", "one", "two"]);
    assert!(deque != ["one", "zero", "two"]);
    assert!(deque != ["zero", "one"]);
    println!("{result} {}", words.join(" "));
}
