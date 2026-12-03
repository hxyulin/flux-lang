trait Base {
    type Node;
}
trait Directed: Base {
    type Neighbors: Iterator<Item = Self::Node>;
    fn neighbors(&self) -> Self::Neighbors;
}
trait Neighbors: Base {
    type Iter: Iterator<Item = Self::Node>;
    fn iter(&self) -> Self::Iter;
}
struct Undirected<G>(G);
impl<G: Base> Base for Undirected<G> {
    type Node = G::Node;
}
impl<G: Directed> Neighbors for Undirected<G> {
    type Iter = std::iter::Chain<G::Neighbors, G::Neighbors>;
    fn iter(&self) -> Self::Iter {
        self.0.neighbors().chain(self.0.neighbors())
    }
}
struct Graph;
impl Base for Graph {
    type Node = u8;
}
impl Directed for Graph {
    type Neighbors = std::array::IntoIter<u8, 2>;
    fn neighbors(&self) -> Self::Neighbors {
        [3, 5].into_iter()
    }
}
trait Mode {
    type Output<T>;
    fn bind<T, F: FnOnce() -> T>(f: F) -> Self::Output<T>;
    fn combine<T, U, V, F: FnOnce(T, U) -> V>(
        a: Self::Output<T>,
        b: Self::Output<U>,
        f: F,
    ) -> Self::Output<V>;
}
struct Emit;
impl Mode for Emit {
    type Output<T> = T;
    fn bind<T, F: FnOnce() -> T>(f: F) -> T {
        f()
    }
    fn combine<T, U, V, F: FnOnce(T, U) -> V>(a: T, b: U, f: F) -> V {
        f(a, b)
    }
}
struct Check;
impl Mode for Check {
    type Output<T> = ();
    fn bind<T, F: FnOnce() -> T>(_: F) {}
    fn combine<T, U, V, F: FnOnce(T, U) -> V>(_: (), _: (), _: F) {}
}
fn collect<M: Mode>(item: M::Output<u8>) -> M::Output<Vec<u8>> {
    let init = M::bind(|| Vec::new());
    M::combine(init, item, |mut values, item| {
        values.push(item);
        values
    })
}
fn count<M: Mode>() -> M::Output<usize> {
    M::bind(|| 7)
}

trait Component: 'static {}

trait Parent: Component {
    type Collection: Collection;
    fn collection(&self) -> &Self::Collection;
}

trait Collection {
    type Iter<'a>: Iterator<Item = u32>
    where
        Self: 'a;
    fn iter(&self) -> Self::Iter<'_>;
}

type Source<'a, P> = <<P as Parent>::Collection as Collection>::Iter<'a>;

impl Collection for [u32; 3] {
    type Iter<'a> = std::iter::Copied<std::slice::Iter<'a, u32>>;

    fn iter(&self) -> Self::Iter<'_> {
        self.as_slice().iter().copied()
    }
}

impl Component for [u32; 3] {}

impl Parent for [u32; 3] {
    type Collection = Self;

    fn collection(&self) -> &Self {
        self
    }
}

fn last_child<'a, P: Parent>(parent: &'a P) -> Option<u32>
where
    Source<'a, P>: DoubleEndedIterator,
{
    parent.collection().iter().next_back()
}

trait Event: Sized + 'static {
    type Trigger<'a>: TriggerFor<Self>;
}

trait TriggerFor<E: Event> {
    fn len(&self) -> usize;
}

impl<'a, E: Event<Trigger<'a> = &'a str>> TriggerFor<E> for &'a str {
    fn len(&self) -> usize {
        str::len(self)
    }
}

trait Pattern: 'static {
    type Event: Event;
}

type Trigger<'a, P> = <<P as Pattern>::Event as Event>::Trigger<'a>;

struct View<'w, 't, P: Pattern>(&'w mut Trigger<'t, P>);

trait Mark<I> {
    fn value() -> u8;
}

struct Touch;

impl Event for Touch {
    type Trigger<'a> = &'a str;
}

impl Pattern for Touch {
    type Event = Self;
}

impl Mark<View<'static, 'static, Touch>> for Touch {
    fn value() -> u8 {
        12
    }
}

fn read_marker<P: Pattern, F: Mark<View<'static, 'static, P>>>() -> u8 {
    F::value()
}

trait StaticMarker {}
impl<I: 'static> StaticMarker for (I,) {}

fn static_marker<T: StaticMarker>() -> usize {
    11
}

fn projected_callback<P: Pattern>() -> impl Fn() -> usize {
    || static_marker::<(View<'static, 'static, P>,)>()
}

trait Lens {
    type Item<'a, 'b>;
}

trait LensOwner {
    type ReadOnly: Lens;
}

impl Lens for Touch {
    type Item<'a, 'b> = &'a u32;
}

impl LensOwner for Touch {
    type ReadOnly = Self;
}

struct Selection<'a, 'b, D: LensOwner, S: 'a>(&'a S, &'b u32, std::marker::PhantomData<D>)
where
    D::ReadOnly: Lens<Item<'a, 'b> = &'a S>;

impl<'a, 'b, D: LensOwner, S: 'a> Selection<'a, 'b, D, S>
where
    D::ReadOnly: Lens<Item<'a, 'b> = &'a S>,
{
    fn new(value: &'a S, index: &'b u32) -> Self {
        Self(value, index, std::marker::PhantomData)
    }
}

trait Param {
    type State: 'static;
    type Item<'w, 's>: Param<State = Self::State>;

    fn read<'w, 's>(
        state: &'s mut Self::State,
        world: &'w u32,
    ) -> Result<Self::Item<'w, 's>, ()>;
}

struct Reader<'w, 's, M>(&'w u32, &'s mut u32, std::marker::PhantomData<M>);
struct State<M>(u32, std::marker::PhantomData<fn() -> M>);

impl<'w, 's, M: 'static> Param for Reader<'w, 's, M> {
    type State = State<M>;
    type Item<'world, 'state> = Reader<'world, 'state, M>;

    fn read<'world, 'state>(
        state: &'state mut Self::State,
        world: &'world u32,
    ) -> Result<Self::Item<'world, 'state>, ()> {
        Ok(Reader(world, &mut state.0, std::marker::PhantomData))
    }
}

struct Nonempty<'w, 's, M>(Reader<'w, 's, M>);

impl<'w, 's, M: 'static> Param for Nonempty<'w, 's, M> {
    type State = <Reader<'w, 's, M> as Param>::State;
    type Item<'world, 'state> = Nonempty<'world, 'state, M>;

    fn read<'world, 'state>(
        state: &'state mut Self::State,
        world: &'world u32,
    ) -> Result<Self::Item<'world, 'state>, ()> {
        let reader = Reader::read(state, world)?;
        if *reader.0 == 0 {
            return Err(());
        }
        Ok(Nonempty(reader))
    }
}

trait Array {
    type Item;
}

impl<T, const N: usize> Array for [T; N] {
    type Item = T;
}

struct Batch<A: Array>(Vec<A::Item>);

impl<A: Array> Batch<A> {
    fn iter_mut(&mut self) -> std::slice::IterMut<'_, A::Item> {
        self.0.iter_mut()
    }
}

impl<A: Array> FromIterator<A::Item> for Batch<A> {
    fn from_iter<I: IntoIterator<Item = A::Item>>(items: I) -> Self {
        Self(items.into_iter().collect())
    }
}

impl<T: Param, const N: usize> Param for Batch<[T; N]> {
    type State = Batch<[T::State; N]>;
    type Item<'w, 's> = Batch<[T::Item<'w, 's>; N]>;

    fn read<'w, 's>(
        state: &'s mut Self::State,
        world: &'w u32,
    ) -> Result<Self::Item<'w, 's>, ()> {
        state.iter_mut().map(|item| T::read(item, world)).collect()
    }
}

trait Measure<M> {
    type Output;
    fn measure(&self, value: M) -> Self::Output;
}

struct Length;

impl<'a> Measure<&'a str> for Length {
    type Output = usize;

    fn measure(&self, value: &'a str) -> usize {
        value.len()
    }
}

trait Dispatch<Output, Marker> {
    fn dispatch(&self, value: Marker) -> Output;
}

impl<M, F: Measure<M>> Dispatch<F::Output, (M,)> for F {
    fn dispatch(&self, value: (M,)) -> F::Output {
        self.measure(value.0)
    }
}

trait Color<'a> {
    type Output;
    type Error;
}

struct Gray;

impl Color<'_> for Gray {
    type Output = u8;
    type Error = ();
}

type IntoColor<Output> = fn(u8) -> Output;

fn parse_color<'a, P: Color<'a>>(
    convert: IntoColor<P::Output>,
) -> Result<P::Output, P::Error> {
    Ok(convert(3))
}

fn main() {
    assert_eq!(Undirected(Graph).iter().sum::<u8>(), 16);
    assert_eq!(collect::<Emit>(9), vec![9]);
    collect::<Check>(());
    assert_eq!(count::<Emit>(), 7usize);
    assert_eq!(last_child(&[10, 20, 30]), Some(30));
    println!("{}", read_marker::<Touch, Touch>());
    println!("{}", projected_callback::<Touch>()());
    let text = String::from("family");
    println!("{}", <&str as TriggerFor<Touch>>::len(&text.as_str()));
    let value = 5u32;
    let index = 7;
    let selection = Selection::<Touch, _>::new(&value, &index);
    println!("{}", selection.0 + selection.1);
    struct NotClone(u8);
    let items = [NotClone(3), NotClone(5), NotClone(7)];
    let mut a = items.windows(2);
    let mut b = a.clone();
    assert_eq!(a.next().unwrap()[0].0, b.next().unwrap()[0].0);
    println!("{:?}", [1u8, 2, 3].windows(2).enumerate());
    let mut state = State::<u8>(5, std::marker::PhantomData);
    let world = 7;
    let Nonempty(Reader(world, stored, _)) = Nonempty::read(&mut state, &world).unwrap();
    *stored += *world;
    println!("{}", state.0);
    let mut batch = Batch::<[State<u8>; 2]>(vec![
        State(5, std::marker::PhantomData),
        State(6, std::marker::PhantomData),
    ]);
    let items = Batch::<[Nonempty<'_, '_, u8>; 2]>::read(&mut batch, &7).unwrap();
    for Nonempty(Reader(world, stored, _)) in items.0 {
        *stored += *world;
    }
    println!("{} {}", batch.0[0].0, batch.0[1].0);
    let text = String::from("measure");
    println!(
        "{}",
        <Length as Dispatch<usize, (&str,)>>::dispatch(&Length, (&text,))
    );
    println!("{}", parse_color::<Gray>(|value| value * 2).unwrap());
}
