use std::borrow::Cow;
use std::error::Error;

const DATA: &[u8] = &[2, 3, 5];
const LAST: Option<(&u8, &[u8])> = DATA.split_last();
const FIRST_TWO: Option<(&[u8; 2], &[u8])> = DATA.split_first_chunk();
const LAST_TWO: Option<(&[u8], &[u8; 2])> = DATA.split_last_chunk();
const EMPTY_SUFFIX: Option<(&[u8], &[u8; 0])> = DATA.split_last_chunk();
const TOO_LONG: Option<(&[u8; 4], &[u8])> = DATA.split_first_chunk();

const fn update(values: &mut Vec<u8>) -> (usize, *mut u8, *mut u8) {
    let capacity = values.capacity();
    values.as_mut_slice()[0] = 8;
    let start = values.as_mut_ptr();
    let range = values.as_mut_slice().as_mut_ptr_range();
    (capacity, start, range.start)
}

fn main() {
    let (last, prefix) = LAST.unwrap();
    let (first_two, suffix) = FIRST_TWO.unwrap();
    let (_, last_two) = LAST_TWO.unwrap();
    println!("{last} {prefix:?} {first_two:?} {suffix:?} {last_two:?}");
    println!("{} {}", EMPTY_SUFFIX.unwrap().0.len(), TOO_LONG.is_none());

    let mut values = Vec::with_capacity(8);
    values.push(2);
    values.push(3);
    let (capacity, start, range_start) = update(&mut values);
    println!("{capacity} {}", start == range_start);
    let values = Box::<[u8; 3]>::try_from(values).unwrap_err();
    println!("{} {:?}", values.capacity(), Box::<[u8; 2]>::try_from(values).unwrap());

    let message = String::from("borrowed");
    let borrowed = Box::<dyn Error>::from(Cow::Borrowed(message.as_str()));
    let owned = Box::<dyn Error + Send + Sync>::from(Cow::Owned(String::from("owned")));
    drop(message);
    println!("{borrowed} {owned}");
}
