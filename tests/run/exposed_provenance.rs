use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

fn main() {
    let mut values = [2u32, 11, 22];
    // SAFETY: The reconstructed pointers are used within the array lifetime.
    unsafe {
        let raw: *mut [u32] = &mut values;
        let exposed = raw.expose_provenance();
        assert_eq!(exposed, raw.addr());
        let restored = with_exposed_provenance_mut::<u32>(exposed);
        *restored.add(1) += 6;
        let data: *const [u32] = &values;
        let readable = with_exposed_provenance::<u32>(data.expose_provenance());
        println!("{} {}", *readable, *readable.add(1));
    }
}
