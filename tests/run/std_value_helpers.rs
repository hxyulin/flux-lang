use std::cell::{Cell, RefCell, RefMut, UnsafeCell};
use std::pin::Pin;
use std::time::Duration;

const TOGGLED: bool = {
    let mut value = true;
    value.toggle();
    value
};
const DIFFERENCE: Duration = Duration::from_mins(3).abs_diff(Duration::from_hours(1));
const HUGE: Duration = Duration::from_nanos_u128(Duration::MAX.as_nanos());
const RATIO: f32 = Duration::from_millis(321).div_duration_f32(Duration::from_secs(2));
static PINNED: u8 = 12;
const PIN: Pin<&'static u8> = Pin::static_ref(&PINNED);
const OPT: Option<u32> = {
    let mut option = Some(1);
    option.as_mut_slice()[0] = 3;
    option
};
const EMPTY_OPTION_LEN: usize = None::<u32>.as_mut_slice().len();
const RESULT: Result<u32, u8> = Ok(Ok(54)).flatten();

fn no_projection(_: &mut (u8, u8)) -> Option<&mut u8> {
    None
}

fn second(pair: &mut (u8, u8)) -> Option<&mut u8> {
    Some(&mut pair.1)
}

fn main() {
    assert!(!TOGGLED);
    assert_eq!(false.ok_or(4), Err(4));
    assert_eq!(
        true.ok_or_else(|| -> u8 { panic!("obsolete error") }),
        Ok(())
    );
    assert_eq!(false.ok_or_else(|| 17), Err(17));
    assert_eq!(DIFFERENCE.as_secs(), 3420);
    assert_eq!(HUGE, Duration::MAX);
    assert_eq!(RATIO.to_bits(), 0.1605f32.to_bits());
    assert_eq!(OPT, Some(3));
    assert_eq!(EMPTY_OPTION_LEN, 0);
    assert_eq!(Some((5, 8)).unzip(), (Some(5), Some(8)));
    assert_eq!(None::<(i32, i32)>.unzip(), (None, None));
    assert_eq!(Some(7).map_or_default(|value| value + 9), 16);
    assert_eq!(None::<u32>.map_or_default(|_| 1u32), 0);
    assert_eq!(RESULT, Ok(54));
    assert_eq!(Ok::<_, u8>(Err::<u32, _>(63)).flatten(), Err(63));
    assert_eq!(Err::<Result<u32, u8>, _>(94).flatten(), Err(94));
    assert_eq!(Ok::<_, u8>(7).map_or_default(|value| value + 9), 16);
    assert_eq!(Err::<u32, _>(31).map_or_default(|_| 1u32), 0);
    let mut iter = std::iter::chain([3, 5], [7]).peekable();
    assert_eq!(iter.next_if_map::<u32>(|n| Err(n + 10)), None);
    assert_eq!(
        iter.next_if_map_mut::<u32>(|n| {
            *n += 1;
            None
        }),
        None
    );
    assert_eq!(iter.next_if_map(|n| Ok(n * 2)), Some(28));
    assert_eq!(iter.next(), Some(5));
    assert_eq!(iter.next(), Some(7));
    assert_eq!(iter.next_if_map(|n| Ok(n)), None);
    assert_eq!(*PIN.get_ref(), 12);
    let static_cell = Box::leak(Box::new(79));
    assert_eq!(*Pin::static_mut(static_cell).into_ref().get_ref(), 79);

    let cells = Cell::new([2u8, 3, 5]);
    cells.as_array_of_cells()[1].set(7);
    assert_eq!(cells.into_inner(), [2, 7, 5]);
    let mut data = [11, 13];
    let view = UnsafeCell::from_mut(&mut data[..]);
    unsafe {
        view.as_mut_unchecked()[1] = 19;
        assert_eq!(view.as_ref_unchecked(), &[11, 19]);
    }
    let cell = UnsafeCell::new(23);
    assert_eq!(unsafe { cell.replace(29) }, 23);
    assert_eq!(cell.into_inner(), 29);

    let cell = RefCell::new((31, 37));
    let original = match RefMut::filter_map(cell.borrow_mut(), no_projection) {
        Err(original) => original,
        Ok(_) => panic!("unexpected projection"),
    };
    assert!(unsafe { cell.try_borrow_unguarded() }.is_err());
    let mut projected = RefMut::filter_map(original, second).unwrap();
    *projected = 41;
    drop(projected);
    assert_eq!(unsafe { cell.try_borrow_unguarded() }.unwrap(), &(31, 41));

    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind, set_hook};
        set_hook(Box::new(|_| {}));
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _ = RefMut::filter_map(cell.borrow_mut(), |_| -> Option<&mut u8> {
                panic!("projection panicked")
            });
        }));
        assert!(result.is_err());
        assert!(cell.try_borrow_mut().is_ok());
        assert!(catch_unwind(|| Duration::from_mins(u64::MAX)).is_err());
        assert!(catch_unwind(|| Duration::from_hours(u64::MAX)).is_err());
        assert!(catch_unwind(|| Duration::from_nanos_u128(Duration::MAX.as_nanos() + 1)).is_err());
    }

    println!("{DIFFERENCE:?} {RATIO} {:?}", cell.borrow());
}
