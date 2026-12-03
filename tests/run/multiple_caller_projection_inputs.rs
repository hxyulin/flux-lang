use std::ops::Add;

fn add<'a, L, R: 'a, O>(lhs: L, rhs: &'a R) -> O
where
    L: Add<R, Output = O> + Add<&'a R, Output = O>,
{
    lhs.add(rhs)
}

struct Value(u32);

impl Add<u32> for Value {
    type Output = u32;

    fn add(self, rhs: u32) -> u32 {
        self.0 + rhs
    }
}

impl Add<&u32> for Value {
    type Output = u32;

    fn add(self, rhs: &u32) -> u32 {
        self.0 + *rhs
    }
}

fn add_wide<'a, L, R: 'a>(lhs: L, rhs: &'a R) -> u64
where
    L: Add<R, Output = u32> + Add<&'a R, Output = u64>,
{
    lhs.add(rhs)
}

struct Wide(u32);

impl Add<u32> for Wide {
    type Output = u32;

    fn add(self, rhs: u32) -> u32 {
        self.0 + rhs
    }
}

impl Add<&u32> for Wide {
    type Output = u64;

    fn add(self, rhs: &u32) -> u64 {
        u64::from(self.0) + u64::from(*rhs)
    }
}

fn main() {
    let rhs = 3;
    println!("{} {}", add(Value(4), &rhs), add_wide(Wide(5), &rhs));
}
