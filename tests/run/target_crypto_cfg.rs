#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
fn main() {
    const FEATURES: [bool; 4] = [
        cfg!(target_feature = "neon"),
        cfg!(target_feature = "aes"),
        cfg!(target_feature = "sha2"),
        cfg!(target_feature = "sha3"),
    ];
    #[cfg(all(
        target_feature = "aes",
        target_feature = "sha2",
        target_feature = "sha3"
    ))]
    let enabled = true;
    #[cfg(not(all(
        target_feature = "aes",
        target_feature = "sha2",
        target_feature = "sha3"
    )))]
    let enabled = false;
    println!("{FEATURES:?} {enabled}");
}

#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
fn main() {}
