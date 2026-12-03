use std::num::Wrapping;

#[repr(transparent)]
struct Wrapped(Wrapping<i32>);

#[unsafe(no_mangle)]
static NATIVE_VALUE: i32 = 47;

macro_rules! symbol_prefix {
    () => {
        "NATIVE_"
    };
}

macro_rules! safe_abs {
    () => {
        #[link_name = concat!("a", "bs")]
        safe fn absolute(n: Wrapped) -> Wrapped;
    };
}

macro_rules! declarations {
    ($name:ident) => {
        safe_abs!();
        #[link_name = concat!(symbol_prefix!(), stringify!($name))]
        static value: i32;
        #[cfg(any())]
        missing!();
    };
}

unsafe extern "C" {
    declarations!(VALUE);
}

fn main() {
    // SAFETY: the declared symbol is the immutable static above.
    let Wrapped(result) = absolute(Wrapped(Wrapping(-23)));
    println!("{} {}", result, unsafe { value });
}
