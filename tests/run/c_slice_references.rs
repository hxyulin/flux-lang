#[allow(improper_ctypes_definitions)]
extern "C" fn slice_prefix(bytes: &[u8]) -> &[u8] {
    &bytes[..2]
}

fn main() {
    let bytes = [41, 1, 99];
    let prefix = slice_prefix(&bytes);
    println!("{} {}", prefix.len(), prefix[0] + prefix[1]);
}
