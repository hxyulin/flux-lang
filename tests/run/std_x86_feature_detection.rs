#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
fn main() {
    use std::arch::is_x86_feature_detected;

    macro_rules! report {
        ($($name:tt),* $(,)?) => {
            $(println!("{}: {}", $name, is_x86_feature_detected!($name,));)*
        };
    }
    report!(
        "abm",
        "adx",
        "aes",
        "avx",
        "avx2",
        "avx512bf16",
        "avx512bitalg",
        "avx512bw",
        "avx512cd",
        "avx512dq",
        "avx512er",
        "avx512f",
        "avx512fp16",
        "avx512gfni",
        "avx512ifma",
        "avx512pf",
        "avx512vaes",
        "avx512vbmi",
        "avx512vbmi2",
        "avx512vl",
        "avx512vnni",
        "avx512vp2intersect",
        "avx512vpclmulqdq",
        "avx512vpopcntdq",
        "avxifma",
        "avxneconvert",
        "avxvnni",
        "avxvnniint16",
        "avxvnniint8",
        "bmi1",
        "bmi2",
        "cmpxchg16b",
        "ermsb",
        "f16c",
        "fma",
        "fxsr",
        "gfni",
        "kl",
        "lzcnt",
        "mmx",
        "movbe",
        "pclmulqdq",
        "popcnt",
        "rdrand",
        "rdseed",
        "rtm",
        "sha",
        "sha512",
        "sm3",
        "sm4",
        "sse",
        "sse2",
        "sse3",
        "sse4.1",
        "sse4.2",
        "sse4a",
        "ssse3",
        "tbm",
        "tsc",
        "vaes",
        "vpclmulqdq",
        "widekl",
        "xsave",
        "xsavec",
        "xsaveopt",
        "xsaves",
    );
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
