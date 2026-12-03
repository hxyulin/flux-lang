const REGISTER: *const u8 = 0xe000_ef50 as *const _;

fn main() {
    let high = 0xffff_ffff_ffff_ffff as *const u8;
    let complemented = !0xe000_ef50 as *const u8;
    let signed = -1isize as *const u8;
    assert_eq!(high.addr(), usize::MAX);
    assert_eq!(signed.addr(), usize::MAX);
    assert_eq!(complemented.addr(), !0xe000_ef50usize);
    assert_eq!(!1 as char, 'þ');
    println!("{:x}", REGISTER.addr());
}
