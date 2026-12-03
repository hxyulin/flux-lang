use std::boxed::BoxedArrayIntoIter;
use std::cell::Cell;
use std::convert::Infallible;

fn into_never(value: Result<u16, Infallible>) -> Result<u16, !> {
    value
}

fn check_traits<T: Copy + Eq + Ord + std::fmt::Debug + std::error::Error + std::hash::Hash>() {}

struct DropSpy<'a>(&'a Cell<usize>);

impl Drop for DropSpy<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn main() {
    check_traits::<Infallible>();
    let converted = into_never(u16::try_from(41u8).map(|n| n + 1));
    assert_eq!(converted.unwrap(), 42);

    let boxed = Box::new([1, 2, 3, 4]);
    let original = boxed.as_ptr();
    let mut iter: BoxedArrayIntoIter<i32, 4> = boxed.into_iter();
    assert_eq!(iter.as_slice().as_ptr(), original);
    assert_eq!(iter.next(), Some(1));
    assert_eq!(iter.next_back(), Some(4));
    iter.as_mut_slice()[0] = 12;
    assert_eq!(format!("{iter:?}"), "BoxedArrayIntoIter([12, 3])");
    assert_eq!(iter.clone().collect::<Vec<_>>(), [12, 3]);
    assert_eq!(iter.len(), 2);
    assert_eq!(iter.collect::<Vec<_>>(), [12, 3]);
    assert_eq!(Box::new([(); 0]).into_iter().len(), 0);
    assert_eq!(Box::new([(); 8]).into_iter().count(), 8);

    let drops = Cell::new(0);
    let mut owners = Box::new([DropSpy(&drops), DropSpy(&drops), DropSpy(&drops)]).into_iter();
    drop(owners.next().unwrap());
    assert_eq!(drops.get(), 1);
    drop(owners);
    assert_eq!(drops.get(), 3);
    println!("boxed array iteration and the never type");
}
