use std::sync::atomic::{AtomicU32, Ordering};

static CALLS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn first() {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn second() {
    // Runs after `first`: the section keeps the order of the array.
    let calls = CALLS.load(Ordering::Relaxed);
    CALLS.store(calls * 10 + 2, Ordering::Relaxed);
}

#[used]
#[cfg_attr(
    target_vendor = "apple",
    unsafe(link_section = "__DATA,__mod_init_func,mod_init_funcs")
)]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
static INITIALIZERS: [unsafe extern "C" fn(); 2] = [first, second];

#[used]
#[cfg_attr(target_vendor = "apple", unsafe(link_section = "__DATA,__flux_units"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".data.flux_units"))]
static RECORD: u32 = 17;

#[cfg_attr(target_vendor = "apple", unsafe(link_section = "__TEXT,__flux_units"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".text.flux_units"))]
fn sectioned(value: u32) -> u32 {
    value + 3
}

mod a {
    pub fn helper(v: &[u32]) -> u32 {
        v.iter().map(|x| super::sectioned(*x)).sum()
    }
}
mod b {
    pub fn other(v: &[u32]) -> usize {
        v.iter().filter(|x| **x > 2).count()
    }
}

fn main() {
    let v = vec![1, 2, 3, 4];
    println!(
        "{} {} {} {}",
        CALLS.load(Ordering::Relaxed),
        *std::hint::black_box(&RECORD),
        a::helper(&v),
        b::other(&v)
    );
}
