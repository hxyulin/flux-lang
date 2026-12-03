trait Sealed {
    type Input;
}

struct Pixel;
impl Sealed for Pixel {
    type Input = u8;
}

trait Transform: Sized + 'static {
    fn run<O: Sealed<Input = Self>>(key: &()) -> &'_ (dyn Fn(&[Self], &mut [Self]) + Send + Sync);
}

impl Transform for u8 {
    fn run<O: Sealed<Input = Self>>(_key: &()) -> &'_ (dyn Fn(&[Self], &mut [Self]) + Send + Sync) {
        &|source: &[u8], dest: &mut [u8]| dest.copy_from_slice(source)
    }
}

fn main() {
    let mut output = [0u8, 0];
    u8::run::<Pixel>(&())(&[4, 9], &mut output);
    println!("{output:?}");
}
