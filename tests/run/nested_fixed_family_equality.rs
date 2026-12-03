trait Relation {
    type Target;
}

trait Data {
    type Item<'w, 's>;
}

trait Query {
    type ReadOnly: Data;
}

fn sibling<'w, 's, D, R>(item: <D::ReadOnly as Data>::Item<'w, 's>) -> Option<&'w R::Target>
where
    D: Query,
    R: Relation + 'w,
    D::ReadOnly: Data<Item<'w, 's> = (Option<&'w R>, Option<&'w R::Target>)>,
{
    let (_, target) = item;
    target
}

struct R;

impl Relation for R {
    type Target = u32;
}

struct Q;
struct View;

impl Query for Q {
    type ReadOnly = View;
}

impl Data for View {
    type Item<'w, 's> = (Option<&'w R>, Option<&'w u32>);
}

fn main() {
    let value = 42;
    println!("{}", sibling::<Q, R>((None, Some(&value))).unwrap());
}
