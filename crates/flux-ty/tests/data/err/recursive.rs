struct List {
    head: i32,
    tail: List,
}

struct T(i32, (T, i32));

struct Ok {
    list: Wrapper,
}

struct Wrapper(i32);

enum Chain {
    Link(i32, Chain),
    End,
}

fn main() {
    let chain = Chain::Link(1, Chain::Link(2, Chain::End));
}
