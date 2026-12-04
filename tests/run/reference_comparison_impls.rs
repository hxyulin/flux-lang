// Comparisons through `PartialEq` impls for reference types themselves.

struct Reversed(i32);

impl PartialEq<&Reversed> for &Reversed {
    fn eq(&self, other: &&Reversed) -> bool {
        self.0 != other.0
    }
}

impl PartialEq<i32> for &Reversed {
    fn eq(&self, other: &i32) -> bool {
        self.0 == *other
    }
}

#[derive(PartialEq)]
struct Derived(i32);

fn main() {
    let (a, b) = (Reversed(1), Reversed(2));
    println!("{} {} {}", &a == &b, &a == &a, &a != &b);
    let r = &a;
    println!("{} {}", r == 1, r != 1);
    println!("{} {}", &Derived(1) == &Derived(1), &&Derived(1) != &&Derived(2));
}
