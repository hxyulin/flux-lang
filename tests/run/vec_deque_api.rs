use std::collections::VecDeque;

fn wrapping_and_capacity() {
    for capacity in 2..13 {
        for head in 0..capacity {
            for back in 0..=head {
                let mut deque = VecDeque::with_capacity(capacity);
                for value in 0..capacity {
                    deque.push_back(value);
                }
                for _ in 0..head {
                    deque.pop_front();
                }
                for value in capacity..capacity + back {
                    deque.push_back(value);
                }
                let expected: Vec<_> = (head..capacity + back).collect();
                let old_capacity = deque.capacity();
                assert_eq!(deque.make_contiguous(), expected.as_slice());
                assert!(deque.as_slices().1.is_empty());
                assert_eq!(deque.capacity(), old_capacity);
                deque.shrink_to_fit();
                assert_eq!(deque.make_contiguous(), expected.as_slice());

                let mut wrapped = VecDeque::with_capacity(capacity);
                for value in 0..capacity {
                    wrapped.push_back(value);
                }
                for _ in 0..head {
                    wrapped.pop_front();
                }
                for value in capacity..capacity + back {
                    wrapped.push_back(value);
                }
                assert!(wrapped.try_reserve_exact(usize::MAX).is_err());
                assert!(wrapped.try_reserve(usize::MAX).is_err());
                assert!(wrapped.iter().copied().eq(expected.iter().copied()));
                let extra = wrapped.capacity() - wrapped.len() + 1;
                wrapped.try_reserve_exact(extra).unwrap();
                assert!(wrapped.iter().copied().eq(expected.iter().copied()));
                wrapped.reserve_exact(expected.len() + 16);
                assert!(wrapped.iter().copied().eq(expected.iter().copied()));
            }
        }
    }

    let mut zeros = VecDeque::new();
    zeros.push_front(());
    zeros.push_back(());
    assert!(zeros.try_reserve(usize::MAX).is_err());
    assert_eq!(zeros.make_contiguous().len(), 2);
    zeros.retain_back(1);
    assert_eq!(zeros.len(), 1);
}

#[cfg(panic = "unwind")]
fn drops_after_unwind(keep_back: bool) {
    use std::panic::{AssertUnwindSafe, catch_unwind, set_hook};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    struct Item(usize);

    impl Drop for Item {
        fn drop(&mut self) {
            let flag = 1 << self.0;
            assert_eq!(DROPPED.fetch_or(flag, Ordering::Relaxed) & flag, 0);
            if self.0 == 4 {
                panic!("one destructor unwinds");
            }
        }
    }

    set_hook(Box::new(|_| {}));
    DROPPED.store(0, Ordering::Relaxed);
    let mut deque = VecDeque::with_capacity(6);
    for id in 0..6 {
        deque.push_back(Item(id));
    }
    drop(deque.pop_front());
    drop(deque.pop_front());
    deque.push_back(Item(6));
    deque.push_back(Item(7));
    let result = catch_unwind(AssertUnwindSafe(|| {
        if keep_back {
            deque.retain_back(1);
        } else {
            deque.truncate(1);
        }
    }));
    assert!(result.is_err());
    let remaining = if keep_back { 7 } else { 2 };
    assert_eq!(deque.len(), 1);
    assert_eq!(deque.front().unwrap().0, remaining);
    assert_eq!(DROPPED.load(Ordering::Relaxed), 255 ^ (1 << remaining));
    drop(deque);
    assert_eq!(DROPPED.load(Ordering::Relaxed), 255);
}

fn ordering_and_hash() {
    use std::cmp::Ordering;
    use std::hash::{Hash, Hasher};

    struct Trace(Vec<u8>);

    impl Hasher for Trace {
        fn finish(&self) -> u64 {
            0
        }

        fn write(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    let mut wrapped = VecDeque::with_capacity(4);
    wrapped.extend([0_u8, 1, 2, 3]);
    assert_eq!(wrapped.pop_front(), Some(0));
    wrapped.push_back(4);
    let contiguous = VecDeque::from([1_u8, 2, 3, 4]);
    let prefix = VecDeque::from([1_u8, 2, 3]);
    assert_eq!(wrapped.cmp(&contiguous), Ordering::Equal);
    assert_eq!(wrapped.cmp(&prefix), Ordering::Greater);
    assert!(wrapped < VecDeque::from([1, 2, 4]));
    assert_eq!(
        VecDeque::from([f32::NAN]).partial_cmp(&VecDeque::from([0.0_f32])),
        None
    );
    let mut first = Trace(Vec::new());
    let mut second = Trace(Vec::new());
    let mut expected = Trace(Vec::new());
    wrapped.hash(&mut first);
    contiguous.hash(&mut second);
    4_usize.hash(&mut expected);
    for value in [1_u8, 2, 3, 4] {
        value.hash(&mut expected);
    }
    assert_eq!(first.0, expected.0);
    assert_eq!(first.0, second.0);
}

fn main() {
    wrapping_and_capacity();
    ordering_and_hash();

    let mut deque: VecDeque<i32> = [2, 4, 6, 8].into_iter().collect();
    assert_eq!(deque.binary_search(&6), Ok(2));
    assert_eq!(deque.binary_search_by(|x| x.cmp(&7)), Err(3));
    assert_eq!(deque.partition_point(|x| *x < 7), 3);
    *deque.push_front_mut(1) = 0;
    *deque.push_back_mut(10) = 12;
    *deque.insert_mut(3, 5) = 7;
    assert_eq!(
        deque.pop_front_if(|v| {
            *v += 1;
            false
        }),
        None
    );
    assert_eq!(deque.pop_front_if(|v| *v == 1), Some(1));
    assert_eq!(deque.pop_back_if(|v| *v == 12), Some(12));
    assert_eq!(deque.swap_remove_front(1), Some(4));
    assert_eq!(deque.swap_remove_back(1), Some(7));
    let mut tail = deque.split_off(1);
    assert_eq!(deque.make_contiguous(), &[2]);
    assert_eq!(tail.make_contiguous(), &[8, 6]);
    deque.append(&mut tail);
    assert!(tail.is_empty());
    deque.resize(5, 2);
    deque.retain_back(3);
    deque.resize_with(5, || 13);
    deque.truncate(4);
    deque.shrink_to(6);
    assert_eq!(deque.make_contiguous(), &[6, 2, 2, 13]);

    #[cfg(panic = "unwind")]
    {
        drops_after_unwind(false);
        drops_after_unwind(true);
    }

    println!("{:?}", deque.make_contiguous());
}
