use std::ptr::NonNull;

static VALUE: u32 = 17;
const SHARED: NonNull<u32> = NonNull::from_ref(&VALUE);

fn main() {
    assert_eq!(SHARED.as_ptr().cast_const(), std::ptr::from_ref(&VALUE));
    let mut values = [11, 22, 33];
    let mut pointer = NonNull::from_mut(&mut values[1..]);
    // SAFETY: The slice remains live, and the exclusive borrow is used only
    // through the pointer until this update completes.
    unsafe { pointer.as_mut()[0] = 47 };
    let shared = NonNull::from_ref(&values[..]);
    assert_eq!(shared.as_ptr().len(), 3);
    // SAFETY: The shared slice is still live and is read without mutation.
    println!("{:?}", unsafe { shared.as_ref() });
}
