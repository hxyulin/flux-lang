use std::ffi::{VaList, c_char};

unsafe extern "C" {
    fn vsnprintf(dst: *mut c_char, len: usize, fmt: *const c_char, args: VaList<'_>) -> i32;
}

unsafe extern "C" fn collect(tag: i32, mut args: ...) -> i32 {
    let mut copy = args.clone();
    let first = unsafe { args.next_arg::<i32>() };
    let copied = unsafe { copy.next_arg::<i32>() };
    assert_eq!(first, copied);
    let decimal = unsafe { args.next_arg::<f64>() };
    let number = unsafe { args.next_arg::<*const i32>() };
    let mut text = [0u8; 64];
    let len = unsafe {
        vsnprintf(
            text.as_mut_ptr().cast(),
            text.len(),
            c"%d".as_ptr(),
            args,
        )
    };
    println!("{} {} {} {} {}", tag, first, decimal, unsafe { *number }, text[0]);
    len
}

unsafe extern "C" fn stack_arguments(
    a: i32, b: i32, c: i32, d: i32, e: i32, f: i32, g: i32, h: i32,
    i: i32, j: i32, mut args: ...,
) -> i32 {
    let extra = unsafe { args.next_arg::<i32>() };
    a + b + c + d + e + f + g + h + i + j + extra
}

fn main() {
    let number = 97;
    let entry: unsafe extern "C" fn(i32, ...) -> i32 = collect;
    unsafe {
        println!("{}", entry(11, -5i32, 2.5f64, &raw const number, 42i32));
        println!("{}", stack_arguments(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11i32));
    }
}
