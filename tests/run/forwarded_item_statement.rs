macro_rules! declarations {
    (@make Measure) => {
        declarations!(@inner)
    };
    (@inner) => {
        #[cfg_attr(any(), inline)]
        fn value<T: Base>() -> u32 {
            T::read()
        }
    };
}

trait Base {
    fn read() -> u32;
}
trait Measure {
    fn measure() -> u32;
}
struct Marker;
impl Base for Marker {
    fn read() -> u32 {
        47
    }
}

macro_rules! function {
    ($owner:ty, $interface:ident) => {
        impl $interface for $owner {
            fn measure() -> u32 {
                use crate::Base;
                declarations!(@make $interface);
                #[cfg_attr(any(), inline)]
                fn alias<T: Base>() -> u32 { value::<T>() }
                alias::<$owner>()
            }
        }
    };
}

macro_rules! inner_scope {
    () => {
        const _: () = {
            function!(Marker, Measure);
        };
    };
}
inner_scope!();

fn main() {
    println!("{}", Marker::measure());
}
