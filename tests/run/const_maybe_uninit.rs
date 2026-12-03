use core::{cell::UnsafeCell, mem::MaybeUninit};

struct Slot<T>(UnsafeCell<MaybeUninit<T>>);
unsafe impl<T: Send + Sync> Sync for Slot<T> {}
impl<T> Slot<T> {
    const fn new() -> Self { Self(UnsafeCell::new(MaybeUninit::uninit())) }
}
static SLOT: Slot<Vec<u32>> = Slot::new();
const EMPTY: [MaybeUninit<u32>; 4] = [MaybeUninit::uninit(); 4];
const BORROW: MaybeUninit<&u32> = MaybeUninit::uninit();
const OPTIONAL: Option<MaybeUninit<bool>> = Some(MaybeUninit::uninit());
const READY: u32 = unsafe { MaybeUninit::new(42).assume_init() };
enum Void {}
const VOID: MaybeUninit<Void> = MaybeUninit::uninit();

trait Property { type Stored; }
struct Key;
impl Property for Key { type Stored = u32; }
struct Projected<T: Property>(MaybeUninit<T::Stored>);
const PROJECTED: Projected<Key> = Projected(MaybeUninit::uninit());

const ZERO: u32 = unsafe { core::mem::zeroed() };
const NICHE: Option<&str> = unsafe { MaybeUninit::<Option<&str>>::zeroed().assume_init() };
const PATCHED: [u32; 2] = {
    let mut value = MaybeUninit::<[u32; 2]>::zeroed();
    unsafe {
        value.as_mut_ptr().cast::<u32>().add(1).write(9);
        value.assume_init()
    }
};
static ZERO_ARRAY: MaybeUninit<[u32; 20]> = MaybeUninit::zeroed();
static ZERO_REF_BYTES: MaybeUninit<&u32> = MaybeUninit::zeroed();

#[repr(u8)]
enum Tag {
    Nonzero = 1,
    Zero = 0,
}

const ZERO_TAG: Tag = unsafe { MaybeUninit::<Tag>::zeroed().assume_init() };

#[repr(transparent)]
struct TagPair([Tag; 2]);

const TAG_BYTES: [u8; 4] = [0, 1, 254, 255];
// SAFETY: the union can hold any two initialized bytes. The slice keeps the
// source allocation and both tagged elements are one-byte aligned.
const RAW_TAGS: &[MaybeUninit<TagPair>] = unsafe {
    core::slice::from_raw_parts(TAG_BYTES.as_ptr().cast(), 2)
};
// SAFETY: the first two bytes are valid Tag discriminants.
const TAGS: TagPair = unsafe { RAW_TAGS[0].assume_init_read() };
// SAFETY: the last two bytes are initialized and read without interpreting a Tag.
const RAW_TAG_BYTES: [u8; 2] = unsafe { RAW_TAGS[1].as_ptr().cast::<[u8; 2]>().read() };
// SAFETY: the pointer selects the second element and reads its union storage.
static RAW_TAG_COPY: MaybeUninit<TagPair> = unsafe { RAW_TAGS.as_ptr().add(1).read() };

#[repr(u8)]
enum Payload {
    One(u32) = 1,
    Two(u32) = 2,
}

#[inline(never)]
fn zeroed_payload() -> MaybeUninit<Payload> {
    MaybeUninit::zeroed()
}

fn main() {
    assert_eq!(ZERO, 0);
    assert!(NICHE.is_none());
    assert_eq!(PATCHED, [0, 9]);
    assert!(matches!(ZERO_TAG, Tag::Zero));
    assert!(matches!(TAGS.0, [Tag::Zero, Tag::Nonzero]));
    assert_eq!(RAW_TAG_BYTES, [254, 255]);
    // SAFETY: the union contains two initialized bytes.
    assert_eq!(unsafe { RAW_TAG_COPY.as_ptr().cast::<[u8; 2]>().read() }, RAW_TAG_BYTES);
    assert_eq!(unsafe { ZERO_ARRAY.assume_init() }, [0; 20]);
    assert_eq!(unsafe { ZERO_REF_BYTES.as_ptr().cast::<usize>().read() }, 0);
    let runtime = MaybeUninit::<[u32; 20]>::zeroed();
    assert_eq!(unsafe { runtime.assume_init() }, [0; 20]);
    let raw_payload = zeroed_payload();
    // SAFETY: zeroed_payload initializes the enum tag byte without interpreting it.
    assert_eq!(unsafe { raw_payload.as_ptr().cast::<u8>().read() }, 0);

    let mut projected = PROJECTED.0;
    assert_eq!(*projected.write(42), 42);
    let mut values = EMPTY;
    for (i, value) in values.iter_mut().enumerate() { value.write(i as u32 + READY); }
    let sum: u32 = values.into_iter().map(|value| unsafe { value.assume_init() }).sum();
    let mut pair = MaybeUninit::<[&u32; 2]>::uninit();
    let slots: &mut [MaybeUninit<&u32>] = pair.as_mut();
    slots[0].write(&READY);
    let slots: &mut [MaybeUninit<&u32>; 2] = pair.as_mut();
    slots[1].write(&READY);
    let slots: &[MaybeUninit<&u32>; 2] = pair.as_ref();
    assert_eq!(unsafe { *slots[0].assume_init_ref() }, &READY);
    let slots: &[MaybeUninit<&u32>] = pair.as_ref();
    assert_eq!(slots.len(), 2);
    assert_eq!(unsafe { pair.assume_init() }, [&READY; 2]);
    let mut reference = BORROW;
    reference.write(&READY);
    println!("{} {} {} {}", sum, unsafe { *reference.assume_init() }, OPTIONAL.is_some(), core::mem::size_of_val(&VOID));
    unsafe {
        SLOT.0.get().write(MaybeUninit::new(vec![3, 7]));
        let owned = SLOT.0.get().read().assume_init();
        println!("{}", owned.iter().copied().sum::<u32>());
    }
}
