use std::mem::MaybeUninit;

const COPIED: [u16; 2] = {
    let mut storage = [MaybeUninit::<u16>::uninit(); 2];
    let values = storage.write_copy_of_slice(&[3, 5]);
    values[1] = 7;
    let values = unsafe { storage.assume_init_ref() };
    *values.as_array::<2>().unwrap()
};

fn strings() {
    fn assert_error<E: std::error::Error + 'static>() {}

    assert_error::<std::string::ParseError>();
    let le = [0x34, 0xd8, 0x1e, 0xdd, 0x61, 0];
    let be = [0xd8, 0x34, 0xdd, 0x1e, 0, 0x61];
    assert_eq!(String::from_utf16le(&le).unwrap(), "𝄞a");
    assert_eq!(String::from_utf16be(&be).unwrap(), "𝄞a");
    assert_eq!(String::from_utf16le_lossy(&[0, 0xd8, 0xfe]), "��");
    assert_eq!(String::from_utf16be_lossy(&[0xd8, 0, 0xfe]), "��");
    let odd = String::from_utf16le(&[0xff]).unwrap_err();
    let surrogate = String::from_utf16be(&[0xd8, 0]).unwrap_err();
    assert_eq!(odd.to_string(), "invalid utf-16: odd number of bytes");
    assert_eq!(
        surrogate.to_string(),
        "invalid utf-16: lone surrogate found"
    );
    println!("{odd:?} {surrogate:?}");

    let mut bytes = Vec::with_capacity(24);
    bytes.extend_from_slice(b"kept");
    let pointer = bytes.as_ptr();
    let text = String::from_utf8_lossy_owned(bytes);
    assert_eq!(text.as_ptr(), pointer);
    let (raw, len, capacity) = text.into_raw_parts();
    assert_eq!(raw as *const u8, pointer);
    let text = unsafe { String::from_raw_parts(raw, len, capacity) };
    assert_eq!(text, "kept");
    let parsed: Result<String, std::string::ParseError> = "owned".parse();
    assert_eq!(parsed.unwrap(), "owned");
    assert_eq!(
        String::from_utf8(vec![0xff]).unwrap_err().into_utf8_lossy(),
        "�"
    );
    assert_eq!(
        String::from_utf8_lossy_owned(vec![b'a', 0xff, 0xe2, 0x82]),
        "a��"
    );
}

#[cfg(panic = "unwind")]
fn drops_on_failed_clone() {
    use std::panic::{AssertUnwindSafe, catch_unwind, set_hook};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROPS: AtomicUsize = AtomicUsize::new(0);

    struct Item(usize, bool);

    impl Clone for Item {
        fn clone(&self) -> Self {
            assert!(self.0 < 2, "third clone fails");
            Item(self.0, true)
        }
    }

    impl Drop for Item {
        fn drop(&mut self) {
            if self.1 {
                DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    set_hook(Box::new(|_| {}));
    let source = [Item(0, false), Item(1, false), Item(2, false)];
    let mut storage = [const { MaybeUninit::uninit() }; 3];
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            storage.write_clone_of_slice(&source);
        }))
        .is_err()
    );
    assert_eq!(DROPS.load(Ordering::Relaxed), 2);
}

fn boxed_storage() {
    let mut value = Box::<String>::new_uninit();
    let address = value.as_mut_ptr();
    value.write(String::from("boxed"));
    let value = unsafe { value.assume_init() };
    assert_eq!(&*value as *const String, address);
    assert_eq!(*value, "boxed");

    let zeroed = unsafe { Box::<u64>::new_zeroed().assume_init() };
    assert_eq!(*zeroed, 0);
    let mut slice = Box::<[u16]>::new_zeroed_slice(3);
    slice[1].write(9);
    let slice = unsafe { slice.assume_init() };
    assert_eq!(&*slice, &[0, 9, 0]);
    let empty = unsafe { Box::<[String]>::new_zeroed_slice(0).assume_init() };
    assert!(empty.is_empty());
    let zst = unsafe { Box::<[()]>::new_zeroed_slice(7).assume_init() };
    assert_eq!(zst.len(), 7);

    let mut original = Box::new(8_u32);
    let address = Box::as_mut_ptr(&mut original);
    unsafe { address.write(12) };
    let (old, storage) = Box::take(original);
    assert_eq!(old, 12);
    let restored = Box::write(storage, 21);
    assert_eq!(Box::as_ptr(&restored), address);
    let updated = Box::map(restored, |value| -(value as i32));
    assert_eq!(Box::as_ptr(&updated), address.cast::<i32>());
    assert_eq!(*updated, -21);
    let expanded = Box::map(updated, |value| [value, -value]);
    assert_eq!(*expanded, [-21, 21]);

    let words: Box<[u16]> = Box::new([2, 3, 5]);
    let raw = Box::into_non_null(words);
    let words = unsafe { Box::from_non_null(raw) };
    assert_eq!(&*words, &[2, 3, 5]);
}

fn main() {
    strings();
    boxed_storage();

    let mut values = Vec::from_fn(3, |i| [i as u16, i as u16 + 10]);
    *values.insert_mut(1, [20, 21]) = [30, 31];
    let pointer = values.as_ptr().cast::<u16>();
    let values = values.into_flattened();
    assert_eq!(values.as_ptr(), pointer);
    let (ptr, len, capacity) = values.into_parts();
    let values = unsafe { Vec::from_parts(ptr, len, capacity) };
    assert_eq!(values, [0, 10, 30, 31, 1, 11, 2, 12]);
    assert!(Vec::from_fn(3, |_| [0u8; 0]).into_flattened().is_empty());
    assert_eq!(Vec::from_fn(3, |_| [(); 2]).into_flattened().len(), 6);

    assert_eq!(COPIED, [3, 7]);
    let mut array = [1i32, 2, 3, 4, 5];
    let (prefix, chunks) = array.as_mut_slice().as_rchunks_mut::<2>();
    prefix[0] = 0;
    chunks[1][1] = 6;
    let (first, rest) = array.as_mut_slice().split_first_chunk_mut::<2>().unwrap();
    first[1] = 9;
    let (_, last) = rest.split_last_chunk_mut::<2>().unwrap();
    last[0] = 7;
    assert_eq!(array, [0, 9, 3, 7, 6]);
    let slice = array.as_slice();
    assert_eq!(slice.trim_prefix(&[0, 9]), &[3, 7, 6]);
    assert_eq!(slice.trim_suffix(&[7, 6]), &[0, 9, 3]);
    assert_eq!(slice.strip_circumfix(&[0, 9], &[7, 6]), Some(&[3][..]));
    let range = slice.subslice_range(&slice[2..4]).unwrap();
    assert_eq!((range.start, range.end), (2, 4));
    assert_eq!(slice.element_offset(&slice[4]), Some(4));
    assert_eq!(slice.element_offset(&1234), None);

    let mut shared = slice;
    assert!(shared.split_off(..=usize::MAX).is_none());
    assert_eq!(shared.split_off(..=1), Some(&[0, 9][..]));
    assert_eq!(shared.split_off_first(), Some(&3));
    assert_eq!(shared.split_off_last(), Some(&6));
    assert_eq!(shared, &[7]);

    let mut separate = [1, 2, 3, 4, 5];
    let mut shared = separate.as_mut_slice();
    assert!(shared.split_off_mut(10..).is_none());
    shared.split_off_mut(3..).unwrap()[0] = 14;
    *shared.split_off_first_mut().unwrap() = 11;
    *shared.split_off_last_mut().unwrap() = 13;
    assert_eq!(shared, &[2]);
    assert_eq!(separate, [11, 2, 13, 14, 5]);

    let mut slots = [const { MaybeUninit::uninit() }; 2];
    let source = [String::from("old"), String::from("new")];
    let cloned = slots.write_clone_of_slice(&source);
    assert_eq!(cloned[1], "new");
    unsafe { slots.assume_init_drop() };

    #[cfg(panic = "unwind")]
    drops_on_failed_clone();
    println!("{values:?} {array:?}");
}
