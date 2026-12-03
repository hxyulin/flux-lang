use std::ops::Add;

trait Numeric: Sized + for<'a> Add<&'a Self, Output = Self> {}
impl Numeric for i32 {}

struct Count(u32);

impl Add<&Count> for Count {
    type Output = Count;

    fn add(self, other: &Count) -> Count {
        Count(self.0 + other.0)
    }
}

impl Numeric for Count {}

fn combine<T: Numeric>(left: T, right: &T) -> T {
    left + right
}

fn main() {
    println!("{} {}", combine(17, &30), combine(Count(13), &Count(34)).0);
}
