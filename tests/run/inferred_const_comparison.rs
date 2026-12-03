const fn align_bits(a: i32, b: i32, bits: u32, value: u32) -> u32 {
    let align = a.wrapping_sub(b) as _;
    if align != 0 && align < bits {
        let sticky = (value << bits.wrapping_sub(align) != 0) as u32;
        (value >> align) | sticky
    } else {
        value
    }
}
const ALIGNED: u32 = align_bits(3, 1, 32, 5);
fn main() {
    println!("{ALIGNED}");
}
