struct Stamp(u32);

impl Drop for Stamp {
    fn drop(&mut self) {
        println!("{}", self.0);
    }
}

enum Payload<T> {
    Pair(T, T),
    Array([T; 2]),
}

fn dispose<T>(payload: Payload<T>) {
    drop(payload);
}

fn main() {
    let first = Payload::Pair(Stamp(1), Stamp(2));
    let second = Payload::Array([Stamp(3), Stamp(4)]);
    dispose(first);
    dispose(second);
    let empty: [Stamp; 0] = [];
    drop(empty);
}
