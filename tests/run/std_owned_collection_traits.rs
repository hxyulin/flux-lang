use std::borrow::Cow;
use std::collections::{BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::ffi::CStr;
use std::rc::Rc;
use std::sync::Arc;

fn boxed_values() {
    let mut numbers = Box::new([2, 3]);
    assert_eq!(IntoIterator::into_iter(&numbers).copied().sum::<i32>(), 5);
    for number in &mut numbers {
        *number += 1;
    }
    assert_eq!(*numbers, [3, 4]);

    let text: Box<str> = [Box::from("f"), Box::from("lux")].into_iter().collect();
    let address = text.as_ptr();
    let bytes: Box<[u8]> = text.into();
    assert_eq!(bytes.as_ptr(), address);
    assert_eq!(&*bytes, b"flux");
    let c_text: Box<CStr> = c"flux".into();
    assert_eq!(&*c_text.clone(), c"flux");
}

fn shared_arrays() {
    let slice: Rc<[i32]> = Rc::from(&[4, 5][..]);
    let copy = slice.clone();
    let slice = Rc::<[i32; 3]>::try_from(slice).unwrap_err();
    assert!(Rc::ptr_eq(&slice, &copy));
    let array = Rc::<[i32; 2]>::try_from(slice).unwrap();
    assert_eq!(array.as_ptr(), copy.as_ptr());
    assert_eq!(Rc::strong_count(&array), 2);

    let slice: Arc<[i32]> = Arc::from(&[6, 7][..]);
    let copy = slice.clone();
    let slice = Arc::<[i32; 3]>::try_from(slice).unwrap_err();
    assert!(Arc::ptr_eq(&slice, &copy));
    let array = Arc::<[i32; 2]>::try_from(slice).unwrap();
    assert_eq!(array.as_ptr(), copy.as_ptr());
    assert_eq!(Arc::strong_count(&array), 2);
}

fn collection_iterators() {
    let mut numbers = vec![2, 3, 4];
    let cow: Cow<'_, [i32]> = Cow::Borrowed(&[2, 3, 4]);
    assert_eq!(numbers, cow);
    let mut drain = numbers.drain(..);
    assert_eq!(drain.next(), Some(2));
    assert_eq!(AsRef::<[i32]>::as_ref(&drain), &[3, 4]);
    let mut owned = vec![2, 3, 4].into_iter();
    assert_eq!(owned.next_back(), Some(4));
    assert_eq!(AsRef::<[i32]>::as_ref(&owned), &[2, 3]);

    let mut list = LinkedList::from([2, 3]);
    assert!(list < LinkedList::from([2, 4]));
    assert!(HashSet::from([list.clone()]).contains(&list));
    let mut deque = VecDeque::from([1, 2, 3, 4]);
    let mut drained = deque.drain(1..3);
    assert_eq!(drained.next(), Some(2));
    println!("{drained:?}");
    drop(drained);
    list.push_back(4);
    let list_iter = list.into_iter();
    let deque_iter = deque.into_iter();
    let heap_iter = BinaryHeap::from([8]).into_iter();
    println!(
        "{:?} {:?} {:?}",
        list_iter.clone(),
        deque_iter.clone(),
        heap_iter.clone()
    );

    struct Opaque;
    println!("{:?}", HashMap::from([(3, Opaque)]).into_keys());
    println!("{:?}", HashMap::from([(4, 8)]).into_values());
    let mut set = HashSet::from([9]);
    println!("{:?}", set.drain());
    println!("{:?}", HashSet::from([10]).into_iter());
}

fn main() {
    boxed_values();
    shared_arrays();
    collection_iterators();
}
