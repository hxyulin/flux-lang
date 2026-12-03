trait Combine<D: Dimension> {
    type Output: Dimension;

    fn combine(self, other: D) -> Self::Output;
}

trait Dimension: Sized + for<'a> std::ops::AddAssign<&'a Self> + Combine<Self::Larger> {
    type Larger: Dimension;
}

impl Combine<u32> for u16 {
    type Output = u32;

    fn combine(self, other: u32) -> u32 {
        u32::from(self) + other
    }
}

impl Combine<u32> for u32 {
    type Output = u32;

    fn combine(self, other: u32) -> u32 {
        self + other
    }
}

impl Dimension for u16 {
    type Larger = u32;
}

impl Dimension for u32 {
    type Larger = u32;
}

trait Update: Sized {
    fn update<D: Dimension>(pair: &mut (Self, D), extra: &D);
}

impl Update for u8 {
    fn update<D: Dimension>(pair: &mut (Self, D), extra: &D) {
        pair.0 += 1;
        pair.1 += extra;
    }
}

trait SelectDimension<D: Dimension> {
    type Output: Dimension;
}

impl SelectDimension<u16> for () {
    type Output = u32;
}

trait ViewItems<'a, T: 'a, D: Dimension> {
    type Output;

    fn items(&self, value: &'a T) -> Self::Output;
}

impl<'a, T: 'a, D: Dimension, I: SelectDimension<D>> ViewItems<'a, T, D> for (I,) {
    type Output = (&'a T, core::marker::PhantomData<I::Output>);

    fn items(&self, value: &'a T) -> Self::Output {
        (value, core::marker::PhantomData)
    }
}

fn main() {
    let mut pair = (1_u8, 7_u16);
    u8::update(&mut pair, &3);
    println!("{} {}", pair.0, pair.1.combine(100_000));
    let source = String::from("borrowed");
    let (view, dimension) = ViewItems::<String, u16>::items(&((),), &source);
    let _: core::marker::PhantomData<u32> = dimension;
    assert_eq!(view, "borrowed");
}
