use core::marker::PhantomData;

struct StaticValue<T = &'static u32>(T);
type Pick = fn(StaticValue, &u32) -> &u32;

fn pick<'a>(wrapped: StaticValue, value: &'a u32) -> &'a u32 {
    assert_eq!(*wrapped.0, 17);
    value
}

struct Hold<'a, T = &'a u32>(T, PhantomData<&'a ()>);
type Read = for<'a> fn(Hold<'a>) -> &'a u32;

fn read<'a>(v: Hold<'a>) -> &'a u32 {
    v.0
}

struct Repeat<T, U = T>(T, U);
type Sum = for<'a> fn(Repeat<&'a u32>) -> u32;

fn sum(v: Repeat<&u32>) -> u32 {
    *v.0 + *v.1
}

static BASE: u32 = 17;

fn main() {
    let p: Pick = pick;
    let r: Read = read;
    let s: Sum = sum;
    let local = 29;
    let selected = p(StaticValue(&BASE), &local);
    let stored = r(Hold(selected, PhantomData));
    println!("{}", s(Repeat(stored, &BASE)));
}
