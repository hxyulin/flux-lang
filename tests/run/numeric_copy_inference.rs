trait Numeric: Copy {}
impl Numeric for u32 {}
impl Numeric for f32 {}

fn integers<const N: usize>() -> [u16; N]
where
    u32: Numeric,
{
    let mut values = [0; N];
    for value in values.iter_mut() {
        *value = 7_u16;
    }
    values
}

fn floats<const N: usize>() -> [f64; N]
where
    f32: Numeric,
{
    let mut values = [0.0; N];
    for value in values.iter_mut() {
        *value = 2.5_f64;
    }
    values
}

fn main() {
    assert_eq!(integers::<3>(), [7, 7, 7]);
    assert_eq!(floats::<2>(), [2.5, 2.5]);
    println!("{:?} {:?}", integers::<3>(), floats::<2>());
}
