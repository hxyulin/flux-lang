use core::iter::Peekable;

trait Merge {
    fn merge(&mut self, other: &Self) -> bool;
}

impl Merge for u32 {
    fn merge(&mut self, other: &Self) -> bool {
        *self += *other;
        true
    }
}

struct MergeIter<'a, I, T: 'a>
where
    I: Iterator<Item = &'a T>,
{
    iter: Peekable<I>,
}

impl<'a, I, T> Iterator for MergeIter<'a, I, T>
where
    I: Iterator<Item = &'a T>,
    T: Clone + Merge,
{
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let mut current = self.iter.next()?.clone();
        let mut add = |iter: &mut Peekable<I>| {
            if let Some(value) = iter.peek() {
                if current.merge(value) {
                    iter.next();
                }
            }
        };
        add(&mut self.iter);
        Some(current)
    }
}

fn main() {
    let values = [17u32, 22];
    let mut iter = MergeIter {
        iter: values.iter().peekable(),
    };
    println!("{:?}", iter.next());
}
