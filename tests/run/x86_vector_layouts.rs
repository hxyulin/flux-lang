#[cfg(target_arch = "x86_64")]
fn main() {
    use core::arch::x86_64::*;
    use core::mem::{align_of, size_of, transmute};
    macro_rules! layout {
        ($bytes:literal; $($ty:ty),+) => {$(
            assert_eq!(size_of::<$ty>(), $bytes);
            assert_eq!(align_of::<$ty>(), $bytes);
        )+};
    }
    layout!(16; __m128, __m128d, __m128bh, __m128h);
    layout!(32; __m256, __m256d, __m256bh, __m256h);
    layout!(64; __m512, __m512d, __m512bh, __m512h);

    // SAFETY: these are complete arrays of valid lane representations.
    let (single, double, bfloat, half): (__m128, __m128d, __m128bh, __m128h) = unsafe {
        (
            transmute([0.5f32, 1.0, -2.0, 3.0]),
            transmute([1.25f64, -0.0]),
            transmute([0x3f80u16; 8]),
            transmute([0x3555u16, 0x2000, 0x0001, 0x7bff, 0x1000, 0x8000, 0x7c00, 0x7c01]),
        )
    };
    println!("{single:?}\n{double:?}\n{bfloat:?}\n{half:?}\n{half:.5?}");
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
