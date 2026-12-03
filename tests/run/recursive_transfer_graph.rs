use std::sync::Arc;

struct Root<'a> {
    left: Option<Arc<Leaf<'a>>>,
    right: Option<Arc<Middle<'a>>>,
    value: &'a u32,
}

struct Middle<'a>(Option<Arc<Root<'a>>>, Arc<Leaf<'a>>);

struct Leaf<'a>(Option<Arc<Root<'a>>>, &'a u32);

trait Shared: Send + Sync {
    fn sum(&self) -> u32;
}

impl Shared for Root<'_> {
    fn sum(&self) -> u32 {
        let left = self.left.as_ref().map_or(0, |leaf| *leaf.1);
        let right = self.right.as_ref().map_or(0, |middle| *middle.1.1);
        *self.value + left + right
    }
}

fn main() {
    let one = 2;
    let two = 3;
    let leaf = Arc::new(Leaf(None, &two));
    let root = Root {
        left: Some(Arc::clone(&leaf)),
        right: Some(Arc::new(Middle(None, leaf))),
        value: &one,
    };
    let sum = std::thread::scope(|scope| scope.spawn(|| root.sum()).join().unwrap());
    println!("{sum}");
}
