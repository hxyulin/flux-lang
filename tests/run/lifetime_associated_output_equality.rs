trait BorrowView {
    type View<'a>
    where
        Self: 'a;

    fn borrow_view(&self) -> Self::View<'_>;
}

trait IntoOwned<'a> {
    type Owned: BorrowView<View<'a> = Self>
    where
        Self: 'a;

    fn make_owned(&self) -> Self::Owned;
}

impl BorrowView for String {
    type View<'a> = &'a str;

    fn borrow_view(&self) -> Self::View<'_> {
        self.as_str()
    }
}

impl<'a> IntoOwned<'a> for &'a str {
    type Owned = String;

    fn make_owned(&self) -> Self::Owned {
        String::from(*self)
    }
}

fn render<'a, T: IntoOwned<'a> + 'a>(value: &'a T::Owned) -> T {
    value.borrow_view()
}

fn main() {
    let input = String::from("original");
    let owned = input.as_str().make_owned();
    drop(input);
    let borrowed = render::<&str>(&owned);
    assert_eq!(borrowed, "original");
    println!("{borrowed}");
}
