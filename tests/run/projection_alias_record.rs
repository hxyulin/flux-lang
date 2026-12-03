struct Pair {
    left: u32,
    right: u32,
}
struct Unit {
    value: u32,
}
trait Shape {
    type Record;
}
impl Shape for () {
    type Record = Pair;
}
impl Shape for bool {
    type Record = Unit;
}
type Custom<T> = <T as Shape>::Record;
fn main() {
    let pair = Custom::<()> { left: 40, right: 7 };
    let updated = Custom::<()> { right: 1, ..pair };
    let unit = Custom::<bool> {
        value: updated.left + updated.right,
    };
    println!("{} {}", pair.right, unit.value);
}
