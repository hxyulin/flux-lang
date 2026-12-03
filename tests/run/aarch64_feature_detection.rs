use std::arch::is_aarch64_feature_detected;

macro_rules! print_features {
    ($($name:tt),* $(,)?) => {
        $(println!("{} {}", $name, is_aarch64_feature_detected!($name));)*
    };
}

fn main() {
    print_features!(
        "aes", "asimd", "bf16", "bti", "crc", "dit", "dotprod", "dpb", "dpb2",
        "f32mm", "f64mm", "fcma", "fhm", "flagm", "fp", "fp16", "frintts", "i8mm",
        "jsconv", "lse", "lse2", "mte", "neon", "paca", "pacg", "pmull", "rand",
        "rcpc", "rcpc2", "rdm", "sb", "sha2", "sha3", "sm4", "ssbs", "sve", "sve2",
        "sve2-aes", "sve2-bitperm", "sve2-sha3", "sve2-sm4", "tme",
    );
}
