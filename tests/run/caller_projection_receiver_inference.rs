trait Dimension: Clone {}

impl Dimension for i16 {}
impl Dimension for u64 {}

trait IntoDimension {
    type Dim: Dimension;

    fn into_dimension(self) -> Self::Dim;
}

impl<D: Dimension> IntoDimension for D {
    type Dim = D;

    fn into_dimension(self) -> D {
        self
    }
}

struct View<D>(D);

trait Produced {
    type Dim: Dimension;
}

impl<D: Dimension> Produced for View<D> {
    type Dim = D;
}

trait Producer {
    type Dim: Dimension;
    type Output: Produced<Dim = Self::Dim>;

    fn produce(self) -> Self::Output;
}

impl<D: Dimension> Producer for View<D> {
    type Dim = D;
    type Output = Self;

    fn produce(self) -> Self::Output {
        self
    }
}

trait Broadcast<E: IntoDimension> {
    type Output: Produced<Dim = E::Dim>;

    fn broadcast(self, dimension: E) -> Self::Output;
}

impl<D: Dimension, E: IntoDimension> Broadcast<E> for View<D> {
    type Output = View<E::Dim>;

    fn broadcast(self, dimension: E) -> Self::Output {
        View(dimension.into_dimension())
    }
}

fn broadcast<D: Dimension, D2: Dimension, P>(dimension: D, producer: P) -> View<D>
where
    P: Producer<Dim = D2, Output = View<D2>>,
{
    producer.produce().broadcast(dimension)
}

fn main() {
    let wide: View<u64> = broadcast(1_u64 << 48, View(1_i16));
    let narrow: View<i16> = broadcast(-3_i16, wide);
    println!("{}", narrow.0);
}
