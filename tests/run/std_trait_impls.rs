use std::alloc::Layout;
use std::error::Error;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, IsTerminal};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::task::{RawWaker, RawWakerVTable};

fn hash<T: Hash>(value: T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn print_error(error: &dyn Error) {
    println!("{error}");
}

unsafe fn clone_waker(data: *const ()) -> RawWaker {
    RawWaker::new(data, &TABLE)
}

unsafe fn wake(_: *const ()) {}

static TABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, wake, wake, wake);

fn main() {
    let layout = Layout::from_size_align(16, 8).unwrap();
    println!(
        "{}",
        hash(layout) != hash(Layout::from_size_align(16, 4).unwrap())
    );
    print_error(&Layout::from_size_align(16, 3).unwrap_err());
    print_error(&char::try_from(0x110000_u32).unwrap_err());
    print_error(&u8::try_from('λ').unwrap_err());
    println!(
        "{} {}",
        ErrorKind::NotFound,
        ErrorKind::NotFound < ErrorKind::PermissionDenied
    );
    println!(
        "{}",
        hash(ErrorKind::BrokenPipe) != hash(ErrorKind::WouldBlock)
    );
    println!("{:?}", b'\n'.escape_ascii());
    let mut escaped = 'λ'.escape_debug();
    println!(
        "{:?} {:?} {escaped:?}",
        '\n'.escape_default(),
        'λ'.escape_unicode()
    );
    escaped.next();
    println!("{escaped:?} {escaped}");

    let mut v4 = Ipv4Addr::new(192, 168, 31, 12);
    let mask4 = Ipv4Addr::new(255, 255, 240, 0);
    let mut v6 = Ipv6Addr::from_bits(0x20010db812345678abcdef00fedcba98);
    let mask6 = Ipv6Addr::from_bits(!0u128 << 64);
    println!("{} {}", &v4 & &mask4, &v6 & &mask6);
    v4 |= &!&mask4;
    v6 &= &mask6;
    println!("{v4} {v6}");

    let utf8 = String::from_utf8(vec![0xff]).unwrap_err();
    println!(
        "{} {}",
        utf8 == utf8.clone(),
        std::process::ExitStatus::default().success()
    );
    let file = std::fs::File::open("/dev/null").unwrap();
    let owned: std::os::fd::OwnedFd = file.into();
    println!("{}", owned.is_terminal());

    let vtable = TABLE;
    let null = std::ptr::null();
    let a = RawWaker::new(null, &TABLE);
    let b = RawWaker::new(null, &TABLE);
    let debug = format!("{a:?}");
    let pointer = format!("{:p}", wake as unsafe fn(*const ()));
    println!(
        "{} {} {} {}",
        a == b,
        vtable == TABLE,
        debug.starts_with("RawWaker {"),
        pointer.starts_with("0x")
    );
}
