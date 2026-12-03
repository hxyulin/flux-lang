use std::ops::AddAssign;

#[repr(transparent)]
struct Chunks([u32]);

impl AddAssign<u32> for Chunks {
    fn add_assign(&mut self, value: u32) {
        for item in &mut self.0 {
            *item += value;
        }
    }
}

fn add(chunks: &mut Chunks, value: u32) {
    *chunks += value;
}

fn main() {
    let mut values = [1u32, 3, 5];
    // SAFETY: Chunks is transparent over the slice and uses its metadata.
    let chunks = unsafe { &mut *(&mut values[..] as *mut [u32] as *mut Chunks) };
    add(chunks, 7);
    println!("{values:?}");
}
