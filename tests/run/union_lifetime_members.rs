use std::marker::PhantomData;
use std::mem::{ManuallyDrop, size_of_val};

#[repr(C)]
#[derive(Clone, Copy)]
struct View<'a> {
    data: *const u32,
    marker: PhantomData<&'a u32>,
}

#[repr(C)]
union Views<'a> {
    view: View<'a>,
    pointer: *const View<'a>,
}

fn make_view<'a>(value: &'a u32) -> Views<'a> {
    Views {
        view: View {
            data: value,
            marker: PhantomData,
        },
    }
}

trait Source {
    type Value;
}

struct Text;

impl Source for Text {
    type Value = String;
}

union Storage<S: Source> {
    value: ManuallyDrop<S::Value>,
    raw: [u8; 32],
}

fn round_trip<S: Source>(value: S::Value) -> S::Value {
    let storage = Storage::<S> {
        value: ManuallyDrop::new(value),
    };
    // SAFETY: value is the active field and the union has no destructor.
    ManuallyDrop::into_inner(unsafe { storage.value })
}

fn main() {
    let value = 46;
    let views = make_view(&value);
    // SAFETY: view is active and its pointer names value, which is still live.
    println!("{} {}", size_of_val(&views), unsafe { *views.view.data });
    println!("{}", round_trip::<Text>(String::from("owned")));
    let raw = Storage::<Text> { raw: [7; 32] };
    // SAFETY: raw is the active field.
    println!("{}", unsafe { raw.raw[31] });
}
