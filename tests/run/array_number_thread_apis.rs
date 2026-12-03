use std::fmt::NumBuffer;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static CLONES: AtomicUsize = AtomicUsize::new(0);
static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Record(usize);

impl Clone for Record {
    fn clone(&self) -> Self {
        Self(CLONES.fetch_add(1, Relaxed) + 1)
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Relaxed);
    }
}

const STOPPED: Result<u32, u32> = ControlFlow::Break(7).break_ok();
const CONTINUED: Result<u32, u32> = ControlFlow::Continue(8).continue_ok();
const NUMBER_BUFFER: NumBuffer<i128> = NumBuffer::new();
const NEGATED: i128 = unsafe { (-9i128).unchecked_neg() };
const ALGEBRAIC_SUM: f64 = 1.25f64.algebraic_add(2.0).algebraic_sub(0.25);

#[cfg(panic = "unwind")]
fn array_cleanup() {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let previous = DROPS.load(Relaxed);
    let result = std::panic::catch_unwind(|| {
        std::array::from_fn::<Record, 4, _>(|index| {
            assert!(index < 2);
            Record(index)
        })
    });
    assert!(result.is_err());
    assert_eq!(DROPS.load(Relaxed), previous + 2);
    std::panic::set_hook(hook);
}

fn main() {
    let empty: [Record; 0] = std::array::repeat(Record(0));
    assert!(empty.is_empty());
    assert_eq!(CLONES.load(Relaxed), 0);
    assert_eq!(DROPS.load(Relaxed), 1);
    let records: [Record; 3] = std::array::repeat(Record(0));
    assert_eq!((records[0].0, records[1].0, records[2].0), (1, 2, 0));
    drop(records);
    assert_eq!(DROPS.load(Relaxed), 4);
    #[cfg(panic = "unwind")]
    array_cleanup();

    assert_eq!(STOPPED, Ok(7));
    assert_eq!(CONTINUED, Ok(8));
    assert_eq!(ControlFlow::Continue::<u8, _>(10).break_ok(), Err(10));
    assert_eq!(ControlFlow::Break::<_, u8>(11).continue_ok(), Err(11));
    assert_eq!(NEGATED, 9);
    assert_eq!(ALGEBRAIC_SUM, 3.0);
    assert_eq!(2.5f32.algebraic_mul(4.0).algebraic_div(2.0), 5.0);
    assert_eq!(5.5f32.algebraic_rem(2.0), 1.5);
    assert_eq!(char::MIN, '\0');
    assert_eq!(char::MAX_LEN_UTF8, char::MAX.len_utf8());
    assert_eq!(char::MAX_LEN_UTF16, char::MAX.len_utf16());

    let mut signed = NUMBER_BUFFER;
    assert_eq!(
        i128::MIN.format_into(&mut signed),
        "-170141183460469231731687303715884105728"
    );
    assert_eq!(0i128.format_into(&mut signed), "0");
    assert_eq!(format!("{signed:?}"), "NumBuffer");
    let mut unsigned = NumBuffer::new();
    assert_eq!(
        u128::MAX.format_into(&mut unsigned),
        "340282366920938463463374607431768211455"
    );
    let mut tiny = NumBuffer::new();
    assert_eq!(i8::MIN.format_into(&mut tiny), "-128");
    assert_eq!(1i8.format_into(&mut tiny), "1");
    assert_eq!(std::mem::size_of::<NumBuffer<i128>>(), 40);
    assert_eq!(std::mem::size_of::<NumBuffer<u8>>(), 3);
    println!(
        "{:x} {:x} {:x} {:x}",
        std::f32::consts::GOLDEN_RATIO.to_bits(),
        std::f32::consts::EULER_GAMMA.to_bits(),
        std::f64::consts::GOLDEN_RATIO.to_bits(),
        std::f64::consts::EULER_GAMMA.to_bits()
    );

    let owned = String::from("borrowed by worker");
    let borrowed = owned.as_str();
    // SAFETY: owned stays live until after this worker has joined.
    let worker = unsafe {
        std::thread::Builder::new()
            .name(String::from("borrowed"))
            .spawn_unchecked(move || {
                assert_eq!(std::thread::current().name(), Some("borrowed"));
                borrowed
            })
    }
    .unwrap();
    assert_eq!(worker.join().unwrap(), "borrowed by worker");
}
