use std::cell::Cell;

struct RecordDrop<'a>(&'a Cell<u32>, u32);

impl Drop for RecordDrop<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() * 10 + self.1);
    }
}

fn nested_bindings() {
    let dropped = Cell::new(0);
    for value in [0u8, 1, 2, 1, 2] {
        match value {
            1 | 2
                if match (RecordDrop(&dropped, 1), value) {
                    (_dropped, binding) => binding == 2,
                } =>
            {
                println!("yes {}", dropped.get());
            }
            _ => println!("no {}", dropped.get()),
        }
    }
}

fn retried_guard() {
    let dropped = Cell::new(0);
    let mut tries = 0;
    match (1u8, 1u8) {
        (1, _) | (_, 1)
            if let Some((binding, _)) =
                Some((RecordDrop(&dropped, 1), RecordDrop(&dropped, 2)))
                && {
                    tries += 1;
                    println!("try {tries} {}", dropped.get());
                    tries == 2
                } =>
        {
            println!("match {} {}", binding.1, dropped.get());
        }
        _ => println!("no match"),
    }
    println!("final {}", dropped.get());
}

fn main() {
    nested_bindings();
    retried_guard();
}
