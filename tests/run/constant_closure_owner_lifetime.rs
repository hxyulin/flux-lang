use std::marker::PhantomData;

trait Uniform {
    const CHECK: fn() -> u32;
    const ALIGNMENT: u32;
}

impl Uniform for &i32 {
    const CHECK: fn() -> u32 = || 40;
    const ALIGNMENT: u32 = 2;
}

struct Fields<'a>(PhantomData<&'a i32>);

const fn size<T>() -> u32 {
    core::mem::size_of::<T>() as u32
}

impl<'a> Uniform for Fields<'a> {
    const CHECK: fn() -> u32 =
        || <&'a i32 as Uniform>::CHECK() + <&'a i32 as Uniform>::ALIGNMENT;
    const ALIGNMENT: u32 = 8 + size::<Fields<'a>>();
}

fn main() {
    let answer = <Fields<'_> as Uniform>::CHECK();
    assert_eq!(answer, 42);
    assert_eq!(<Fields<'_> as Uniform>::ALIGNMENT, 8);
    println!("{answer}");
}
