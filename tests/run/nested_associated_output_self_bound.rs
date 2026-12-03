trait Database {
    type Row: Default + Extend<Self::Row> + Send;
}

#[derive(Default)]
struct Total(u32);

impl Extend<Total> for Total {
    fn extend<I: IntoIterator<Item = Total>>(&mut self, rows: I) {
        for row in rows {
            self.0 += row.0;
        }
    }
}

struct Numbers;

impl Database for Numbers {
    type Row = Total;
}

fn collect<T: Default + Extend<T> + Send>(row: T) -> T {
    let mut result = T::default();
    result.extend([row]);
    result
}

trait Executor<'connection> {
    type Db: Database;

    fn collect_row(&self, row: <Self::Db as Database>::Row) -> <Self::Db as Database>::Row {
        let mut total = collect(row);
        require_send(&mut total);
        total
    }
}

fn require_send<T: Send>(_: T) {}

struct Connection<'a>(&'a u32);

impl<'a> Executor<'a> for Connection<'a> {
    type Db = Numbers;
}

fn main() {
    let value = 42;
    let connection = Connection(&value);
    let total = connection.collect_row(Total(*connection.0));
    println!("{}", total.0);
}
