// A function may safely call those whose target features its own imply.
#[target_feature(enable = "neon")]
fn base(x: u32) -> u32 {
    x + 1
}
#[target_feature(enable = "fp16")]
fn half(x: u32) -> u32 {
    base(x) * 2
}
#[target_feature(enable = "dotprod")]
fn dot(x: u32) -> u32 {
    base(x) * 2
}
#[target_feature(enable = "jsconv")]
fn js(x: u32) -> u32 {
    base(x) * 2
}
#[target_feature(enable = "fhm")]
fn fhm(x: u32) -> u32 {
    half(x) + base(x)
}
#[target_feature(enable = "rdm")]
fn rdm(x: u32) -> u32 {
    base(x) * 2
}
#[target_feature(enable = "aes")]
fn aes(x: u32) -> u32 {
    base(x) * 2
}
fn main() {
    println!("{}", unsafe { half(1) + dot(1) + js(1) + fhm(1) + rdm(1) + aes(1) });
}
