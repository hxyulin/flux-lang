use std::num::{NonZeroU8, Saturating, Wrapping};

fn main() {
    let mut wrapped = Wrapping(250_u8);
    wrapped += &11;
    wrapped |= 0x80;
    wrapped %= &Wrapping(100);
    wrapped <<= &9_usize;
    let shifted = &wrapped >> &1_usize;
    println!("{wrapped:#x} {shifted:#b} {}", shifted.0);

    let mut clamped = Saturating(250_u8);
    clamped += &11;
    clamped &= &Saturating(0x71);
    clamped -= 12;
    clamped *= &3;
    clamped /= &2;
    clamped ^= &0xff;
    let masked = &clamped | &Saturating(1);
    println!("{clamped:#X} {masked:#o} {}", (!&masked).0);
    println!(
        "{} {}",
        (-&Saturating(i8::MIN)).0,
        (Saturating(i8::MIN) / &Saturating(-1)).0
    );

    let operands = [Wrapping(250_u8), Wrapping(10), Wrapping(2)];
    let sum: Wrapping<u8> = operands.iter().sum();
    let product: Wrapping<u8> = operands.into_iter().product();
    let operands = [Saturating(25_u8), Saturating(10), Saturating(2)];
    let clamped_sum: Saturating<u8> = operands.into_iter().sum();
    let clamped_product: Saturating<u8> = operands.iter().product();
    println!("{sum} {product} {clamped_sum} {clamped_product}");
    let no_numbers: [Saturating<u16>; 0] = [];
    let no_factors: [Wrapping<u32>; 0] = [];
    println!(
        "{} {}",
        no_numbers.into_iter().sum::<Saturating<u16>>(),
        no_factors.iter().product::<Wrapping<u32>>()
    );

    let mut value = NonZeroU8::new(0x10).unwrap();
    value |= 0x80;
    value |= NonZeroU8::new(1).unwrap();
    println!("{value:#x}");
}
