//! Standard-library macros with ordinary Rust item expansion.

/// Reports whether the running AArch64 system supports the named feature.
#[macro_export]
macro_rules! __is_aarch64_feature_detected {
    ("aes" $(,)?) => { $crate::__detect_aarch64!("aes", "aes") };
    ("asimd" $(,)?) => { $crate::__detect_aarch64!("neon", "neon") };
    ("bf16" $(,)?) => { $crate::__detect_aarch64!("bf16", "bf16") };
    ("bti" $(,)?) => { $crate::__detect_aarch64!("bti", "bti") };
    ("crc" $(,)?) => { $crate::__detect_aarch64!("crc", "crc") };
    ("dit" $(,)?) => { $crate::__detect_aarch64!("dit", "dit") };
    ("dotprod" $(,)?) => { $crate::__detect_aarch64!("dotprod", "dotprod") };
    ("dpb" $(,)?) => { $crate::__detect_aarch64!("dpb", "dpb") };
    ("dpb2" $(,)?) => { $crate::__detect_aarch64!("dpb2", "dpb2") };
    ("f32mm" $(,)?) => { $crate::__detect_aarch64!("f32mm", "f32mm") };
    ("f64mm" $(,)?) => { $crate::__detect_aarch64!("f64mm", "f64mm") };
    ("fcma" $(,)?) => { $crate::__detect_aarch64!("fcma", "fcma") };
    ("fhm" $(,)?) => { $crate::__detect_aarch64!("fhm", "fhm") };
    ("flagm" $(,)?) => { $crate::__detect_aarch64!("flagm", "flagm") };
    ("fp" $(,)?) => { $crate::__detect_aarch64!("fp", "neon") };
    ("fp16" $(,)?) => { $crate::__detect_aarch64!("fp16", "fp16") };
    ("frintts" $(,)?) => { $crate::__detect_aarch64!("frintts", "frintts") };
    ("i8mm" $(,)?) => { $crate::__detect_aarch64!("i8mm", "i8mm") };
    ("jsconv" $(,)?) => { $crate::__detect_aarch64!("jsconv", "jsconv") };
    ("lse" $(,)?) => { $crate::__detect_aarch64!("lse", "lse") };
    ("lse2" $(,)?) => { $crate::__detect_aarch64!("lse2", "lse2") };
    ("mte" $(,)?) => { $crate::__detect_aarch64!("mte", "mte") };
    ("neon" $(,)?) => { $crate::__detect_aarch64!("neon", "neon") };
    ("paca" $(,)?) => { $crate::__detect_aarch64!("paca", "paca") };
    ("pacg" $(,)?) => { $crate::__detect_aarch64!("pacg", "pacg") };
    ("pmull" $(,)?) => { $crate::__detect_aarch64!("pmull", "aes") };
    ("rand" $(,)?) => { $crate::__detect_aarch64!("rand", "rand") };
    ("rcpc" $(,)?) => { $crate::__detect_aarch64!("rcpc", "rcpc") };
    ("rcpc2" $(,)?) => { $crate::__detect_aarch64!("rcpc2", "rcpc2") };
    ("rdm" $(,)?) => { $crate::__detect_aarch64!("rdm", "rdm") };
    ("sb" $(,)?) => { $crate::__detect_aarch64!("sb", "sb") };
    ("sha2" $(,)?) => { $crate::__detect_aarch64!("sha2", "sha2") };
    ("sha3" $(,)?) => { $crate::__detect_aarch64!("sha3", "sha3") };
    ("sm4" $(,)?) => { $crate::__detect_aarch64!("sm4", "sm4") };
    ("ssbs" $(,)?) => { $crate::__detect_aarch64!("ssbs", "ssbs") };
    ("sve" $(,)?) => { $crate::__detect_aarch64!("sve", "sve") };
    ("sve2" $(,)?) => { $crate::__detect_aarch64!("sve2", "sve2") };
    ("sve2-aes" $(,)?) => { $crate::__detect_aarch64!("sve2-aes", "sve2-aes") };
    ("sve2-bitperm" $(,)?) => { $crate::__detect_aarch64!("sve2-bitperm", "sve2-bitperm") };
    ("sve2-sha3" $(,)?) => { $crate::__detect_aarch64!("sve2-sha3", "sve2-sha3") };
    ("sve2-sm4" $(,)?) => { $crate::__detect_aarch64!("sve2-sm4", "sve2-sm4") };
    ("tme" $(,)?) => { $crate::__detect_aarch64!("tme", "tme") };
    ($feature:literal $(,)?) => {
        compile_error!("unknown aarch64 target feature")
    };
    ($($tokens:tt)*) => {
        compile_error!("expected an aarch64 feature name string literal")
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __detect_aarch64 {
    ($feature:literal, $compile_time:literal) => {{
        #[cfg(target_arch = "aarch64")]
        { cfg!(target_feature = $compile_time) || $crate::arch::__aarch64_detected($feature) }
        #[cfg(not(target_arch = "aarch64"))]
        { compile_error!("aarch64 feature detection requires an aarch64 target") }
    }};
}

#[macro_export]
macro_rules! thread_local {
    () => {};
    ($(#[$attr:meta])* $vis:vis static $name:ident: $ty:ty = const { $($init:tt)* }; $($rest:tt)*) => {
        $(#[$attr])*
        $vis static $name: $crate::thread::LocalKey<$ty> =
            $crate::thread::LocalKey::__new(|| const { $($init)* });
        $crate::thread_local! { $($rest)* }
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $ty:ty = $init:expr; $($rest:tt)*) => {
        $(#[$attr])*
        $vis static $name: $crate::thread::LocalKey<$ty> =
            $crate::thread::LocalKey::__new(|| $init);
        $crate::thread_local! { $($rest)* }
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $ty:ty = const { $($init:tt)* }) => {
        $crate::thread_local! { $(#[$attr])* $vis static $name: $ty = const { $($init)* }; }
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $ty:ty = $init:expr) => {
        $crate::thread_local! { $(#[$attr])* $vis static $name: $ty = $init; }
    };
}

/// Reports whether the running x86-64 system supports the named feature.
#[cfg(target_arch = "x86_64")]
#[macro_export]
macro_rules! is_x86_feature_detected {
    ("abm" $(,)?) => { $crate::__detect_x86!("lzcnt") };
    ("adx" $(,)?) => { $crate::__detect_x86!("adx") };
    ("aes" $(,)?) => { $crate::__detect_x86!("aes") };
    ("avx" $(,)?) => { $crate::__detect_x86!("avx") };
    ("avx2" $(,)?) => { $crate::__detect_x86!("avx2") };
    ("avx512bf16" $(,)?) => { $crate::__detect_x86!("avx512bf16") };
    ("avx512bitalg" $(,)?) => { $crate::__detect_x86!("avx512bitalg") };
    ("avx512bw" $(,)?) => { $crate::__detect_x86!("avx512bw") };
    ("avx512cd" $(,)?) => { $crate::__detect_x86!("avx512cd") };
    ("avx512dq" $(,)?) => { $crate::__detect_x86!("avx512dq") };
    ("avx512er" $(,)?) => { $crate::__detect_x86!("avx512er") };
    ("avx512f" $(,)?) => { $crate::__detect_x86!("avx512f") };
    ("avx512fp16" $(,)?) => { $crate::__detect_x86!("avx512fp16") };
    ("avx512gfni" $(,)?) => { $crate::__detect_x86!("gfni") };
    ("avx512ifma" $(,)?) => { $crate::__detect_x86!("avx512ifma") };
    ("avx512pf" $(,)?) => { $crate::__detect_x86!("avx512pf") };
    ("avx512vaes" $(,)?) => { $crate::__detect_x86!("vaes") };
    ("avx512vbmi" $(,)?) => { $crate::__detect_x86!("avx512vbmi") };
    ("avx512vbmi2" $(,)?) => { $crate::__detect_x86!("avx512vbmi2") };
    ("avx512vl" $(,)?) => { $crate::__detect_x86!("avx512vl") };
    ("avx512vnni" $(,)?) => { $crate::__detect_x86!("avx512vnni") };
    ("avx512vp2intersect" $(,)?) => { $crate::__detect_x86!("avx512vp2intersect") };
    ("avx512vpclmulqdq" $(,)?) => { $crate::__detect_x86!("vpclmulqdq") };
    ("avx512vpopcntdq" $(,)?) => { $crate::__detect_x86!("avx512vpopcntdq") };
    ("avxifma" $(,)?) => { $crate::__detect_x86!("avxifma") };
    ("avxneconvert" $(,)?) => { $crate::__detect_x86!("avxneconvert") };
    ("avxvnni" $(,)?) => { $crate::__detect_x86!("avxvnni") };
    ("avxvnniint16" $(,)?) => { $crate::__detect_x86!("avxvnniint16") };
    ("avxvnniint8" $(,)?) => { $crate::__detect_x86!("avxvnniint8") };
    ("bmi1" $(,)?) => { $crate::__detect_x86!("bmi1") };
    ("bmi2" $(,)?) => { $crate::__detect_x86!("bmi2") };
    ("cmpxchg16b" $(,)?) => { $crate::__detect_x86!("cmpxchg16b") };
    ("ermsb" $(,)?) => { $crate::__detect_x86!("ermsb") };
    ("f16c" $(,)?) => { $crate::__detect_x86!("f16c") };
    ("fma" $(,)?) => { $crate::__detect_x86!("fma") };
    ("fxsr" $(,)?) => { $crate::__detect_x86!("fxsr") };
    ("gfni" $(,)?) => { $crate::__detect_x86!("gfni") };
    ("kl" $(,)?) => { $crate::__detect_x86!("kl") };
    ("lzcnt" $(,)?) => { $crate::__detect_x86!("lzcnt") };
    ("mmx" $(,)?) => { $crate::__detect_x86!("mmx") };
    ("movbe" $(,)?) => { $crate::__detect_x86!("movbe") };
    ("pclmulqdq" $(,)?) => { $crate::__detect_x86!("pclmulqdq") };
    ("popcnt" $(,)?) => { $crate::__detect_x86!("popcnt") };
    ("rdrand" $(,)?) => { $crate::__detect_x86!("rdrand") };
    ("rdseed" $(,)?) => { $crate::__detect_x86!("rdseed") };
    ("rtm" $(,)?) => { $crate::__detect_x86!("rtm") };
    ("sha" $(,)?) => { $crate::__detect_x86!("sha") };
    ("sha512" $(,)?) => { $crate::__detect_x86!("sha512") };
    ("sm3" $(,)?) => { $crate::__detect_x86!("sm3") };
    ("sm4" $(,)?) => { $crate::__detect_x86!("sm4") };
    ("sse" $(,)?) => { $crate::__detect_x86!("sse") };
    ("sse2" $(,)?) => { $crate::__detect_x86!("sse2") };
    ("sse3" $(,)?) => { $crate::__detect_x86!("sse3") };
    ("sse4.1" $(,)?) => { $crate::__detect_x86!("sse4.1") };
    ("sse4.2" $(,)?) => { $crate::__detect_x86!("sse4.2") };
    ("sse4a" $(,)?) => { $crate::__detect_x86!("sse4a") };
    ("ssse3" $(,)?) => { $crate::__detect_x86!("ssse3") };
    ("tbm" $(,)?) => { $crate::__detect_x86!("tbm") };
    ("tsc" $(,)?) => { $crate::__detect_x86!("tsc") };
    ("vaes" $(,)?) => { $crate::__detect_x86!("vaes") };
    ("vpclmulqdq" $(,)?) => { $crate::__detect_x86!("vpclmulqdq") };
    ("widekl" $(,)?) => { $crate::__detect_x86!("widekl") };
    ("xsave" $(,)?) => { $crate::__detect_x86!("xsave") };
    ("xsavec" $(,)?) => { $crate::__detect_x86!("xsavec") };
    ("xsaveopt" $(,)?) => { $crate::__detect_x86!("xsaveopt") };
    ("xsaves" $(,)?) => { $crate::__detect_x86!("xsaves") };
    ($feature:literal $(,)?) => {
        compile_error!("unknown x86 target feature")
    };
    ($($tokens:tt)*) => {
        compile_error!("expected an x86 feature name string literal")
    };
}

#[doc(hidden)]
#[cfg(target_arch = "x86_64")]
#[macro_export]
macro_rules! __detect_x86 {
    ($feature:literal) => {{
        cfg!(target_feature = $feature) || $crate::arch::__x86_detected($feature)
    }};
}

#[cfg(not(target_arch = "x86_64"))]
#[macro_export]
macro_rules! is_x86_feature_detected {
    ($($tokens:tt)*) => {
        compile_error!("This macro cannot be used on the current target.")
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __is_loongarch_feature_detected {
    ($($tokens:tt)*) => {
        compile_error!("This macro cannot be used on the current target.")
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __is_riscv_feature_detected {
    ($($tokens:tt)*) => {
        compile_error!("This macro cannot be used on the current target.")
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __is_s390x_feature_detected {
    ($($tokens:tt)*) => {
        compile_error!("This macro cannot be used on the current target.")
    };
}
