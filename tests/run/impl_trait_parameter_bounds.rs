trait Measure {
    fn measure(self) -> usize;
}

impl<T: Iterator<Item = impl AsRef<str>>> Measure for T {
    fn measure(self) -> usize {
        self.map(|part| part.as_ref().len()).sum()
    }
}

trait FirstSome {
    fn first_some(self) -> i32;
}

impl<T: Iterator<Item = Option<impl Into<i32>>>> FirstSome for T {
    fn first_some(mut self) -> i32 {
        self.next().unwrap().unwrap().into()
    }
}

fn main() {
    assert_eq!(["every", "word"].into_iter().measure(), 9);
    assert_eq!([Some(42_i16)].into_iter().first_some(), 42);
    println!("{}", ["one", "more"].into_iter().measure());
}
