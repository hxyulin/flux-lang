use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::ops::ControlFlow;
use std::panic::Location;
use std::pin::Pin;
use std::ptr::NonNull;
use std::time::Duration;

const fn cells() -> (u16, u16, Option<u16>, u16) {
    let mut value = 10;
    let previous = Cell::from_mut(&mut value).replace(20);
    let mut other = Cell::new(2);
    *other.get_mut() += Cell::new(1).get();
    (previous, other.into_inner(), OnceCell::new().into_inner(), RefCell::new(value).into_inner())
}

const fn slices() -> ([u8; 5], usize, usize) {
    let mut values = [0; 5];
    values.copy_from_slice(&[1, 2, 3, 4, 5]);
    values.rotate_left(2);
    values.rotate_right(1);
    values.reverse();
    *values.first_mut().unwrap() += 10;
    *values.last_mut().unwrap() += 20;
    let (first, rest) = values.split_first_mut().unwrap();
    *first += 1;
    *rest.split_last_mut().unwrap().0 += 2;
    let (chunks, remainder) = values.as_chunks_mut::<2>();
    chunks[0][1] += 4;
    remainder[0] += 8;
    let (prefix, chunks) = values.as_rchunks::<2>();
    let count = values.as_slice().as_chunks::<2>().0.len();
    (values, prefix.len(), chunks.len() + count)
}

const fn text() -> ([u8; 4], usize, &'static str, &'static str, bool, bool) {
    let mut buffer = [0; 4];
    let len = 'é'.encode_utf8(&mut buffer).len();
    let (left, right) = " \tété \r".trim_ascii_start().trim_ascii_end().split_at(2);
    (buffer, len, left, right, 'é'.is_lowercase(), 'É'.is_uppercase())
}

const fn pointers() -> (u32, u32, u32) {
    let mut first = MaybeUninit::new(12);
    let mut second = 15;
    // SAFETY: first and second are initialized, distinct local values.
    unsafe {
        let pointer = first.assume_init_mut() as *mut u32;
        let old = pointer.replace(21);
        pointer.swap(&mut second);
        std::ptr::swap_nonoverlapping(pointer, &mut second, 1);
        let mut nonnull = NonNull::from_mut(&mut second);
        let current = *nonnull.as_ref();
        *nonnull.as_mut() += current;
        let copied = first.assume_init_read();
        (old, copied + *first.assume_init_ref() + *pointer.as_ref().unwrap(), second)
    }
}

const fn optional() -> (Option<u8>, Result<Option<u8>, String>, Option<Result<u8, String>>) {
    let mut item = Some(1);
    let previous = item.replace(2);
    let pinned = Pin::new(&mut item).as_pin_mut().unwrap();
    *Pin::into_inner(pinned) += previous.unwrap();
    let shared = Pin::new(&item).as_pin_ref().unwrap();
    let value = *shared.get_ref();
    (item, Some(Ok(value)).transpose(), Ok(Some(value)).transpose())
}

const fn strings() -> (usize, usize, bool, usize, usize, usize, usize) {
    let mut string = String::new();
    let text_len = string.as_mut_str().len();
    // SAFETY: we only read the buffer length and leave UTF-8 intact.
    let vec_len = unsafe { string.as_mut_vec().len() };
    let len = string.len();
    let capacity = string.capacity();
    let empty = string.is_empty();
    let byte_len = string.as_bytes().len();
    let owned = string.into_bytes();
    let owned_len = owned.len();
    std::mem::forget(owned);
    (len, capacity, empty, byte_len, text_len, vec_len, owned_len)
}

const fn network() -> SocketAddr {
    let mut address = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0);
    address.set_ip(Ipv6Addr::UNSPECIFIED);
    address.set_port(5);
    address.set_scope_id(6);
    address.set_flowinfo(7);
    let mut address = SocketAddr::V6(address);
    address.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
    address.set_port(42);
    address
}

const fn wrapping_pointers() -> (u16, u16) {
    let mut values = [10u16, 20, 30];
    let start = values.as_ptr();
    let end = values.as_mut_ptr().wrapping_add(12).wrapping_sub(10);
    // SAFETY: both offsets return to elements within values before use.
    unsafe { (*start.wrapping_sub(3).wrapping_offset(4), *end.wrapping_offset(0)) }
}

const fn byte_fills() -> ([u32; 3], u16, bool) {
    let mut all = MaybeUninit::<[u32; 3]>::uninit();
    let mut single = 0u16;
    let mut flag = false;
    // SAFETY: each pointer has sufficient writable storage. The flag's raw
    // bytes are overwritten with a valid bool before it is read.
    unsafe {
        std::ptr::write_bytes(all.as_mut_ptr(), 0x2a, 1);
        let mut all = all.assume_init();
        all.as_mut_ptr().add(1).write_bytes(0x34, 1);
        NonNull::from_mut(&mut single).write_bytes(0x07, 1);
        let pointer = &raw mut flag;
        pointer.write_bytes(2, 1);
        pointer.write(true);
        (all, single, flag)
    }
}

#[track_caller]
const fn tracked() -> &'static Location<'static> {
    Location::caller()
}

const CELLS: (u16, u16, Option<u16>, u16) = cells();
const SLICES: ([u8; 5], usize, usize) = slices();
const TEXT: ([u8; 4], usize, &str, &str, bool, bool) = text();
const POINTERS: (u32, u32, u32) = pointers();
const OPTIONAL: (Option<u8>, Result<Option<u8>, String>, Option<Result<u8, String>>) = optional();
const COPIED: Result<u16, String> = Ok(&17).copied();
const STRINGS: (usize, usize, bool, usize, usize, usize, usize) = strings();
const NETWORK: SocketAddr = network();
const TIME: f64 = Duration::new(4, 500_000_000).as_secs_f64();
const BREAKS: bool = ControlFlow::<u8>::Break(9).is_break();
const CONTINUES: bool = ControlFlow::<u8>::Continue(()).is_continue();
const WRAPPING: (u16, u16) = wrapping_pointers();
const FILLS: ([u32; 3], u16, bool) = byte_fills();
// SAFETY: the C string literal is a live NUL-terminated string.
const C_TEXT: &CStr = unsafe { CStr::from_ptr(c"source".as_ptr()) };
const LOCATION: &Location<'_> = tracked();

fn main() {
    println!("{CELLS:?} {SLICES:?} {TEXT:?} {POINTERS:?}");
    println!("{OPTIONAL:?} {COPIED:?} {STRINGS:?} {NETWORK} {TIME} {BREAKS} {CONTINUES}");
    println!("{WRAPPING:?} {C_TEXT:?} {} {} {}", LOCATION.file().ends_with("std_const_api.rs"),
             LOCATION.line(), LOCATION.column());
    let mut runtime = [0u32; 2];
    // SAFETY: runtime has writable storage for both initialized u32 values.
    unsafe { runtime.as_mut_ptr().write_bytes(0x2c, runtime.len()); }
    println!("{FILLS:?} {runtime:?}");
}
