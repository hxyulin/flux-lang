trait Storage<V> {
    type Table: AsRef<[V]> + ?Sized;
}

trait Lookup<I, V>: Storage<V> {
    fn find(table: &Self::Table, index: I) -> &V;
}

impl<'a, T, V> Storage<V> for &'a T
where
    T: Storage<V>,
    T::Table: 'a,
{
    type Table = &'a T::Table;
}

impl<'a, T, I, V> Lookup<I, V> for &'a T
where
    T: Lookup<I, V>,
    T::Table: 'a,
{
    fn find(table: &Self::Table, index: I) -> &V {
        T::find(table, index)
    }
}

struct Slice;

impl Storage<u32> for Slice {
    type Table = [u32];
}

impl Lookup<usize, u32> for Slice {
    fn find(table: &[u32], index: usize) -> &u32 {
        &table[index]
    }
}

fn main() {
    let values = [7, 42, 11];
    let table = &values[..];
    println!("{}", <&Slice as Lookup<usize, u32>>::find(&table, 1));
}
