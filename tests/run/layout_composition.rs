use std::alloc::Layout;

const FIELD: Layout = match Layout::from_size_align(6, 4) {
    Ok(layout) => layout,
    Err(_) => panic!("valid layout"),
};
const REPEATED: (Layout, usize) = match FIELD.repeat(3) {
    Ok(pair) => pair,
    Err(_) => panic!("valid repeated layout"),
};

fn main() {
    assert_eq!(REPEATED.0.size(), 22);
    assert_eq!(REPEATED.0.align(), 4);
    assert_eq!(REPEATED.1, 8);
    assert_eq!(
        FIELD.repeat(0).unwrap(),
        (Layout::from_size_align(0, 4).unwrap(), 8)
    );
    assert!(FIELD.repeat(usize::MAX).is_err());
    assert!(FIELD.align_to(0).is_err());
    assert!(FIELD.align_to(3).is_err());
    let packed = FIELD.extend_packed(Layout::new::<u64>()).unwrap();
    assert_eq!((packed.size(), packed.align()), (14, 4));
    assert_eq!(FIELD.dangling_ptr().as_ptr() as usize, 4);
    println!("layouts checked");
}
