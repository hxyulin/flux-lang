// Parts of a body that lie outside its expressions and patterns, which the
// snapshot also shows.
enum Either<T> {
    Left(T),
    Right { value: T },
    Neither,
}

fn pattern_generics(e: Either<i32>) -> i32 {
    match e {
        Either::<i32>::Left(x) => x,
        Either::Right::<i32> { value } => value,
        Either::Neither::<i32> => 0,
    }
}

fn nested_alternatives(v: (i32, Option<i32>)) -> i32 {
    match v {
        (1 | 2, Some(3 | 4)) | (5, _) => 1,
        _ => 0,
    }
}

fn blocks() -> i32 {
    let a = const { 1 + 2 };
    let b = {
        const C: i32 = 3;
        C
    };
    a + b
}

async fn captures(a: i32, (b, _): (i32, i32)) -> i32 {
    a + b
}

fn closures() {
    let _ = async |x: i32| x;
    let _ = async move |x: i32| x;
}

fn assembly(x: u64) {
    unsafe {
        core::arch::asm!("nop // {0}", in(reg) x, options(nomem, nostack));
    }
}
