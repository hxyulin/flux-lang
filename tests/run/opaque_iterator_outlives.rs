fn iter<'a, T>(bytes: &'a [u8]) -> impl Iterator<Item = Result<T, u8>> + 'a {
    let mut bytes = bytes.iter();
    std::iter::from_fn(move || bytes.next().map(|&byte| Err(byte)))
}

fn mapped<'a, T>(bytes: &'a [u8]) -> impl Iterator<Item = Option<Result<T, u8>>> + 'a {
    iter(bytes).map(|item| match item {
        Err(0) => None,
        other => Some(other),
    })
}

struct Query<'a, 'b>(&'a u32, &'b u32);
struct Sorted<'a, 'b, I>(Query<'a, 'b>, I);

impl<'a, 'b> Query<'a, 'b> {
    fn collect(self) -> Sorted<'a, 'b, impl Iterator<Item = u32> + 'a> {
        let keys = vec![*self.0, *self.1];
        Sorted(self, keys.into_iter())
    }

    fn forward(self) -> Sorted<'a, 'b, impl Iterator<Item = u32> + 'a> {
        self.collect()
    }
}

trait Task: Send + 'static {
    fn run(self) -> u32;
}

impl<F: FnOnce() -> u32 + Send + 'static> Task for F {
    fn run(self) -> u32 {
        self()
    }
}

trait Command: Task {}
impl<T: Task> Command for T {}

fn command<T>() -> impl Command {
    || 17
}

fn run_command<C: Command>(command: C) -> u32 {
    command.run()
}

fn run_with_local<'a>(_: &'a u32) -> u32 {
    run_command(command::<&'a u32>())
}

fn main() {
    let bytes = [1, 0, 3];
    let result: Vec<_> = mapped::<&str>(&bytes).collect();
    println!("{result:?}");
    let first = 11;
    let second = Box::new(13);
    let Sorted(query, iter) = Query(&first, &second).forward();
    println!("{} {}", *query.0, iter.sum::<u32>());
    println!("{}", run_with_local(&first));
}
