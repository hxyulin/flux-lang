#![allow(deprecated)]

use std::hash::{DefaultHasher, Hash, Hasher, SipHasher};

fn stream<H: Hasher + Clone>(mut hasher: H) -> u64 {
    let mut bytes = [0u8; 301];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = index as u8;
    }
    let mut incremental = hasher.clone();
    hasher.write(&bytes);
    for chunk in bytes.chunks(11) {
        incremental.write(chunk);
    }
    let first = hasher.finish();
    assert_eq!(first, hasher.finish());
    assert_eq!(first, incremental.finish());
    "interleaved".hash(&mut hasher);
    incremental.write(b"interleaved");
    incremental.write_u8(0xff);
    assert_eq!(hasher.finish(), incremental.finish());
    hasher.write_u32(0x1122_3344);
    incremental.write(&0x1122_3344u32.to_ne_bytes());
    assert_eq!(hasher.finish(), incremental.finish());
    hasher.finish()
}

fn main() {
    let mut keyed = SipHasher::new_with_keys(0x0706050403020100, 0x0f0e0d0c0b0a0908);
    assert_eq!(keyed.finish(), 0x726fdb47dd0e0e31);
    keyed.write(&[0]);
    assert_eq!(keyed.finish(), 0x74f839c593dc67fd);
    assert_eq!(std::mem::size_of::<SipHasher>(), 72);
    assert_eq!(SipHasher::new().finish(), SipHasher::default().finish());
    let from_core = core::hash::SipHasher::new();
    assert_eq!(from_core.finish(), SipHasher::new().finish());

    println!("{:x} {:x}", stream(keyed.clone()), stream(DefaultHasher::new()));
    println!("{keyed:?}");
    println!("{:?}", DefaultHasher::new());
}
