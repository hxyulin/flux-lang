trait Convert {
    type Output;
    fn convert(value: u32) -> Self::Output;
}

struct Number;

macro_rules! implement {
    ($ty:ty, $tr:ty) => {
        impl $tr for $ty {
            type Output = u32;

            fn convert(value: u32) -> <$ty as $tr>::Output {
                value + 3
            }
        }
    };
}

macro_rules! forward {
    ($ty:ty, $tr:ty) => {
        implement!($ty, $tr);
    };
}

forward!(Number, Convert);

fn main() {
    println!("{}", Number::convert(39));
}
