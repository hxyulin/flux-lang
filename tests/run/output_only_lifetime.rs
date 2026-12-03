unsafe fn view<'a>(pointer: *mut u32, len: usize) -> &'a mut [u32] {
    // SAFETY: The caller provides readable and writable storage for all elements.
    unsafe { core::slice::from_raw_parts_mut::<'a, u32>(pointer, len) }
}

fn main() {
    let mut values = [17u32, 29];
    // SAFETY: The array stays initialized, live, and exclusive for the call.
    let slice = unsafe { view::<'_>(values.as_mut_ptr(), 2) };
    slice[0] += 1;
    println!("{:?}", values);
}
