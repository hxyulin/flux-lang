unsafe fn write_pointer(out: *mut *mut u32, value: *mut u32) {
    // SAFETY: The caller supplies a writable slot.
    unsafe { *out = value };
}

fn is_null(pointer: *const u32) -> bool {
    pointer.is_null()
}

fn first(pointer: *const u32) -> u32 {
    // SAFETY: The caller passes a pointer to an initialized element.
    unsafe { *pointer }
}

fn accept_void(pointer: *const core::ffi::c_void) {
    assert!(!pointer.is_null());
}

fn main() {
    let mut value = 42;
    let mut pointer = std::ptr::null_mut();
    // SAFETY: `pointer` is a live writable local, and `value` outlives its use.
    unsafe { write_pointer(&mut pointer as _, &mut value) };
    // SAFETY: `pointer` now points to the live local `value`.
    println!("{}", unsafe { *pointer });
    assert!(is_null(std::ptr::null() as *const _));
    assert!(is_null(std::ptr::null_mut() as *const _));
    assert!(is_null(std::ptr::null::<u16>() as *const _));

    accept_void(&[] as *const _);
    let values = [17u32, 29];
    assert_eq!(first(&values as *const _), 17);
    let element = &values as *const _;
    assert_eq!(first(element), 17);
    accept_void(&values as *const _ as *const _);
    let array: *const [u32; 2] = &values as *const _;
    assert_eq!(array, &raw const values);
}
