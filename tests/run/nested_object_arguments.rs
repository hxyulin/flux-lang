trait Layer<S> {
    fn record(&self, source: &S) -> u32;
}

struct Registry(u32);
struct Inner;

impl Layer<Registry> for Inner {
    fn record(&self, registry: &Registry) -> u32 {
        registry.0
    }
}

type Layers = Vec<Box<dyn Layer<Registry>>>;
type BoxedLayer = Box<dyn Layer<Layers>>;

struct Outer;

impl Layer<Layers> for Outer {
    fn record(&self, layers: &Layers) -> u32 {
        layers[0].record(&Registry(17)) + 1
    }
}

fn main() {
    let layer: BoxedLayer = Box::new(Outer);
    let layers: Layers = vec![Box::new(Inner)];
    println!("{}", layer.record(&layers));
}
