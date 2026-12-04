// A trait object's type names its auto traits. A trait called `Fn` that is
// not `core`'s has no call syntax.

trait Tr {}

mod m {
    pub trait Fn<A> {}
}

fn auto(a: &(dyn Sync + Tr + Send), b: &mut (dyn Fn(u8) -> u8 + Send)) {
    let _: u32 = a;
    let _: u32 = b;
}

fn user(x: &dyn m::Fn<(u8, bool)>) {
    let _: u32 = x;
}

fn main() {}
