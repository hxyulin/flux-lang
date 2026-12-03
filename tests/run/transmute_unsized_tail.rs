#[repr(transparent)]
struct Wrapper<T: ?Sized>(T);

#[repr(C)]
struct Header<T: ?Sized>(u8, T);

fn wrap<T: ?Sized>(value: &T) -> &Wrapper<T> {
    // SAFETY: Wrapper is transparent over T and has the same metadata.
    unsafe { core::mem::transmute(value) }
}

fn raw_round_trip<T: ?Sized>(ptr: *const T) -> *const T {
    // SAFETY: The two raw pointers have the same representation. The
    // intermediate pointer is never dereferenced.
    unsafe {
        let header: *const Header<T> = core::mem::transmute(ptr);
        core::mem::transmute(header)
    }
}

fn main() {
    let value = wrap(&31u32);
    let bytes: &[u8] = &[5, 6];
    let wrapped = wrap(bytes);
    let round_trip = raw_round_trip(bytes as *const [u8]);
    println!(
        "{} {}",
        value.0 + u32::from(wrapped.0[0] + wrapped.0[1]),
        round_trip.len()
    );
}
