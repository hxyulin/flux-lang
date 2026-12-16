//! The four things an `io::Error` can hold, and that it stays one word.
use std::cell::Cell;
use std::error::Error as _;
use std::fmt;
use std::io::{self, Cursor, ErrorKind, Read, Seek, SeekFrom, Write};

thread_local! { static DROPS: Cell<u32> = const { Cell::new(0) }; }

#[derive(Debug)]
struct Counted(u32, Option<fmt::Error>);
impl fmt::Display for Counted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "counted {}", self.0) }
}
impl std::error::Error for Counted {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_ref().map(|error| error as &(dyn std::error::Error + 'static))
    }
}
impl Drop for Counted {
    fn drop(&mut self) { DROPS.set(DROPS.get() + 1); }
}

fn describe(name: &str, error: &io::Error) {
    println!("{name}: {error} | {error:?} | {:?} {:?}", error.kind(), error.raw_os_error());
    println!("  inner {:?}, source {:?}", error.get_ref().map(|e| e.to_string()), error.source().map(|e| e.to_string()));
}

fn fails(step: u32) -> io::Result<u32> {
    match step {
        0 => Ok(7),
        1 => Err(io::Error::from_raw_os_error(2)),
        2 => Err(ErrorKind::TimedOut.into()),
        3 => Err(io::Error::new(ErrorKind::Other, Counted(step, None))),
        _ => [0u8; 2].as_slice().read_exact(&mut [0; 4]).map(|()| 0),
    }
}

fn main() {
    println!("{} {}", size_of::<io::Error>(), align_of::<io::Error>());
    println!("{} {}", size_of::<io::Result<()>>(), size_of::<io::Result<usize>>());
    println!("{}", size_of::<Option<io::Error>>());

    for code in [0, 1, 2, 13, 17, 32, 35, 60, 9999, -1, i32::MIN, i32::MAX] {
        describe("os", &io::Error::from_raw_os_error(code));
    }
    for kind in [
        ErrorKind::NotFound, ErrorKind::PermissionDenied, ErrorKind::WriteZero, ErrorKind::Interrupted,
        ErrorKind::Unsupported, ErrorKind::UnexpectedEof, ErrorKind::OutOfMemory, ErrorKind::Other,
    ] {
        let error = io::Error::from(kind);
        describe("kind", &error);
        println!("  {}", error.kind() == kind);
    }

    describe("eof", &[0u8; 2].as_slice().read_exact(&mut [0; 4]).unwrap_err());
    describe("full", &(&mut [0u8; 2][..]).write_all(&[0; 4]).unwrap_err());
    describe("seek", &Cursor::new([0u8; 2]).seek(SeekFrom::Current(-1)).unwrap_err());
    describe("nul", &std::fs::File::open("a\0b").unwrap_err());
    describe("utf8", &io::read_to_string(&[0xffu8, 0xfe][..]).unwrap_err());

    let mut custom = io::Error::new(ErrorKind::InvalidData, Counted(1, Some(fmt::Error)));
    describe("custom", &custom);
    if let Some(error) = custom.get_mut().and_then(|error| error.downcast_mut::<Counted>()) { error.0 += 10; }
    describe("custom", &custom);
    let custom = custom.downcast::<fmt::Error>().unwrap_err();
    println!("{} drops, still {:?}", DROPS.get(), custom.kind());
    let counted = custom.downcast::<Counted>().unwrap();
    println!("{} drops, {counted}", DROPS.get());
    drop(counted);
    println!("{} drops", DROPS.get());

    let inner = io::Error::other(Counted(2, None)).into_inner().unwrap();
    println!("{} drops, {inner}", DROPS.get());
    drop(inner);
    println!("{} drops", DROPS.get());
    drop(io::Error::other(Counted(3, None)));
    println!("{} drops", DROPS.get());
    println!("{} {}", io::Error::other("text").into_inner().unwrap(), io::Error::from_raw_os_error(2).into_inner().is_none());
    println!("{:?}", io::Error::from(ErrorKind::NotFound).downcast::<Counted>().map_err(|error| error.kind()).err());

    for step in 0..5 {
        match fails(step) {
            Ok(value) => println!("ok {value}"),
            Err(error) => println!("failed: {error}"),
        }
    }
    println!("{} drops", DROPS.get());
    let moved = std::thread::spawn(|| fails(3).unwrap_err()).join().unwrap();
    println!("{moved}");
}
