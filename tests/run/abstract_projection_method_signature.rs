use std::borrow::{Borrow, BorrowMut};

trait AsSlice {
    type Element;
    fn as_slice(&self) -> &[Self::Element];
}

trait AsMutSlice: AsSlice {
    fn as_mut_slice(&mut self) -> &mut [Self::Element];
}

struct Aligned<T>(T);

impl<T: AsSlice> AsSlice for Aligned<T> {
    type Element = T::Element;
    fn as_slice(&self) -> &[T::Element] {
        self.0.as_slice()
    }
}

impl<T: AsMutSlice> AsMutSlice for Aligned<T> {
    fn as_mut_slice(&mut self) -> &mut [T::Element] {
        self.0.as_mut_slice()
    }
}

impl<T> Borrow<[<Aligned<T> as AsSlice>::Element]> for Aligned<T>
where
    Aligned<T>: AsSlice,
{
    fn borrow(&self) -> &[<Aligned<T> as AsSlice>::Element] {
        self.as_slice()
    }
}

impl<T> BorrowMut<[<Aligned<T> as AsSlice>::Element]> for Aligned<T>
where
    Aligned<T>: AsMutSlice,
{
    fn borrow_mut(&mut self) -> &mut [<Aligned<T> as AsSlice>::Element] {
        self.as_mut_slice()
    }
}

impl AsSlice for [u32; 2] {
    type Element = u32;
    fn as_slice(&self) -> &[u32] {
        self
    }
}

impl AsMutSlice for [u32; 2] {
    fn as_mut_slice(&mut self) -> &mut [u32] {
        self
    }
}

fn main() {
    let mut data = Aligned([3, 5]);
    BorrowMut::<[u32]>::borrow_mut(&mut data)[0] = 7;
    println!("{:?}", Borrow::<[u32]>::borrow(&data));
}
