// The arms of these matches test the same discriminants.
use std::cell::Cell;

#[derive(Clone, Debug)]
enum Leaf {
    A,
    B(u8),
    C { x: u8, y: bool },
    D(u8, u8),
    E,
}

#[derive(Clone, Debug)]
enum Node {
    One(Leaf),
    Maybe(Option<Leaf>),
    Two(Leaf, Leaf),
    Boxed(Box<Leaf>),
    Empty,
}

fn bound(node: &Node) -> u32 {
    match node {
        Node::One(Leaf::A) => 1,
        Node::One(Leaf::B(b)) => 2 + u32::from(*b),
        Node::One(Leaf::C { x, y: true }) => 30 + u32::from(*x),
        Node::Maybe(Some(Leaf::B(1))) => 4,
        Node::Maybe(Some(Leaf::D(a, b))) => u32::from(a * b),
        Node::One(Leaf::C { x: 1, .. }) => 5,
        Node::Two(Leaf::A | Leaf::E, Leaf::B(n @ 1..=2)) => 60 + u32::from(*n),
        Node::Two(a, Leaf::E) => 70 + bound(&Node::One(a.clone())),
        Node::Maybe(None) => 8,
        Node::Boxed(leaf) => 900 + bound(&Node::One((**leaf).clone())),
        Node::One(_) => 10,
        Node::Two(..) | Node::Maybe(_) => 11,
        Node::Empty => 12,
    }
}

fn guarded(node: Node, calls: &Cell<u32>) -> u32 {
    let mut count = || {
        calls.set(calls.get() + 1);
        calls.get() % 2 == 0
    };
    match node {
        Node::One(Leaf::B(b)) if b > 1 => 1,
        Node::One(Leaf::B(_)) if count() => 2,
        Node::One(Leaf::D(a, _)) if count() || a == 0 => 3,
        Node::Maybe(Some(leaf)) if count() => bound(&Node::One(leaf)) + 100,
        Node::One(Leaf::B(b)) => 4 + u32::from(b),
        Node::Maybe(Some(Leaf::A)) => 5,
        Node::One(leaf) if count() => bound(&Node::One(leaf)) + 200,
        Node::One(_) | Node::Maybe(Some(_)) => 6,
        _ => 7,
    }
}

fn state_machine(mut leaf: Leaf) -> u32 {
    let mut steps = 0;
    loop {
        steps += 1;
        leaf = match leaf {
            Leaf::A => Leaf::B(0),
            Leaf::B(3) => Leaf::C { x: 1, y: false },
            Leaf::B(n) => Leaf::B(n + 1),
            Leaf::C { x, y: false } => Leaf::C { x: x + 1, y: true },
            Leaf::C { x, .. } => Leaf::D(x, 0),
            Leaf::D(..) => Leaf::E,
            Leaf::E => return steps,
        };
    }
}

fn main() {
    let leaves = [
        Leaf::A,
        Leaf::B(0),
        Leaf::B(1),
        Leaf::B(2),
        Leaf::C { x: 1, y: true },
        Leaf::C { x: 1, y: false },
        Leaf::C { x: 2, y: false },
        Leaf::D(0, 3),
        Leaf::D(2, 3),
        Leaf::E,
    ];
    let mut nodes = vec![Node::Empty, Node::Maybe(None)];
    for leaf in &leaves {
        nodes.push(Node::One(leaf.clone()));
        nodes.push(Node::Maybe(Some(leaf.clone())));
        nodes.push(Node::Boxed(Box::new(leaf.clone())));
        for other in &leaves {
            nodes.push(Node::Two(leaf.clone(), other.clone()));
        }
        println!("{}", state_machine(leaf.clone()));
    }
    let calls = Cell::new(0);
    for node in nodes {
        println!(
            "{node:?} {} {}",
            bound(&node),
            guarded(node.clone(), &calls)
        );
    }
}
