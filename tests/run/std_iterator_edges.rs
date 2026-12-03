#![allow(unnecessary_transmutes)]

use std::borrow::Cow;
use std::cell::Cell;
use std::derive as derive_std;
#[allow(deprecated)]
use std::intrinsics::{copy, copy_nonoverlapping, transmute, write_bytes};
use std::num::{NonZeroU8, NonZeroUsize};
use std::ops::Bound::{Excluded, Included};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};
use std::sync::{LazyLock, OnceLock};

struct Guard<'a>(&'a Cell<usize>);

#[derive_std(Default)]
struct NullPointers {
    immutable: *const i32,
    mutable: *mut std::ffi::c_void,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn first<I, T>(items: I) -> Option<(u8, T)>
where
    I: IntoIterator,
    I::IntoIter: Iterator<Item = (u8, T)>,
{
    items.into_iter().next()
}

fn main() {
    let mut escaped = [b'\n', 0xff, b'B'].escape_ascii();
    let front = escaped.next();
    let back = escaped.next_back();
    let second_back = escaped.next_back();
    println!("{front:?} {back:?} {second_back:?} {escaped} {escaped:?}");
    let reversed: Vec<_> = [0xff_u8, b'\n'].escape_ascii().rev().collect();
    println!("{reversed:?}");
    let mut words = "\u{2003}α β　γ δ\t".split_whitespace();
    let end = words.next_back();
    let start = words.next();
    println!(
        "{start:?} {end:?} {:?} {:?}",
        words.clone().collect::<Vec<_>>(),
        words.rev().collect::<Vec<_>>()
    );

    let start = NonZeroU8::new(253).unwrap();
    let end = NonZeroU8::MAX;
    let mut range = start..=end;
    let len = range.len();
    println!(
        "{len} {:?} {:?} {}",
        range.next(),
        range.next_back(),
        range.len()
    );
    let full = NonZeroUsize::MIN..=NonZeroUsize::MAX;
    println!(
        "{} {}",
        full.len() == usize::MAX,
        (NonZeroUsize::MIN..NonZeroUsize::MAX).len() == usize::MAX - 1
    );

    let values = [1, 2, 3, 4];
    let mut chunks = values.chunks(2);
    chunks.next();
    println!(
        "{:?} {:?} {:?}",
        chunks.clone(),
        values.array_windows::<2>(),
        values.rchunks_exact(3)
    );
    let mut once = std::iter::once(5);
    println!("{once:?}");
    once.next();
    println!("{once:?} {:?} {:?}", Ok::<_, ()>(9).iter(), "ab".bytes());

    let mut value = String::from("cloned");
    let copied = Ok::<_, String>(&mut value).cloned();
    value.push('!');
    let failed = Err::<&mut String, _>(String::from("kept")).cloned();
    println!("{copied:?} {value} {failed:?}");

    let path = Path::new("/a/./b");
    let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
    println!("{parts:?}");

    let mut allocation = [0u32; 2];
    let base = allocation.as_mut_ptr();
    // SAFETY: Both addresses are in the same array, ordered from `base`.
    let distance = unsafe { base.add(1).byte_offset_from_unsigned(base.cast::<u8>()) };
    println!("{distance}");
    let pointers = NullPointers::default();
    println!(
        "{} {}",
        pointers.immutable.is_null(),
        pointers.mutable.is_null()
    );

    let mut bytes = [0u8; 4];
    // SAFETY: The arrays are valid for these accesses. Only copy overlaps.
    let word = unsafe {
        let pointer = bytes.as_mut_ptr();
        write_bytes(pointer, 7, 4);
        copy_nonoverlapping([49, 50].as_ptr(), pointer, 2);
        copy(pointer, pointer.add(1), 3);
        transmute::<[u8; 4], u32>(bytes)
    };
    println!("{:?}", word.to_ne_bytes());
    println!("{:?}", first([(5, String::from("owned"))]));

    let empty: &mut str = Default::default();
    let mut text = String::from("aéBCD");
    let part = text.get((Included(1), Excluded(3)));
    let invalid = text.get((Included(2), Excluded(3)));
    println!("{} {part:?} {invalid:?}", empty.is_empty());
    text[(Included(3), Included(4))].make_ascii_lowercase();
    let valid = <&str>::try_from(std::ffi::OsStr::new(&text));
    let invalid = <&str>::try_from(std::ffi::OsStr::from_bytes(b"a\xff"));
    println!("{valid:?} {}", invalid.unwrap_err().valid_up_to());

    let mut items = [2, 3];
    let borrowed: Cow<'_, [i32]> = Cow::Borrowed(&[2, 3]);
    println!(
        "{} {}",
        items.as_slice() == borrowed,
        items.as_mut_slice() == borrowed
    );
    let divisor = NonZeroU8::new(4).unwrap();
    let mut quotient = 19u8;
    quotient /= divisor;
    let mut remainder = 19u8;
    remainder %= divisor;
    println!(
        "{quotient} {remainder} {} {}",
        19u8 / divisor,
        19u8 % divisor
    );
    println!(
        "{:?} {:?} {:?} {:?}",
        bool::try_from(1u128),
        bool::try_from(-1i8),
        bool::try_from(2u16),
        usize::try_from('🦀')
    );

    let count = Cell::new(0);
    drop(OnceLock::from(Guard(&count)));
    println!("{}", count.get());
    let guard = Guard(&count);
    let ready = LazyLock::new(move || guard);
    LazyLock::force(&ready);
    drop(ready);
    let guard = Guard(&count);
    let pending = LazyLock::new(move || guard);
    drop(pending);
    println!("{}", count.get());
}
