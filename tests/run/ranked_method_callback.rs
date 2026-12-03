use std::borrow::Cow;

struct Field<'text, 'context>(&'text str, &'context &'text str);

impl Field<'_, '_> {
    fn label(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.0)
    }
}

fn labels<T, I, F>(items: I, label: F) -> impl Iterator<Item = (String, T)>
where
    I: IntoIterator<Item = T>,
    F: for<'a> Fn(&'a T) -> Cow<'a, str>,
{
    items.into_iter().map(move |item| {
        let name = label(&item).into_owned();
        (name, item)
    })
}

fn field_labels<'text, 'context>(
    fields: impl IntoIterator<Item = Field<'text, 'context>>,
) -> impl Iterator<Item = (String, Field<'text, 'context>)>
where
    'text: 'context,
{
    labels(fields.into_iter(), |field| field.label())
}

fn main() {
    let storage = String::from("label");
    let text = storage.as_str();
    let (label, field) = field_labels([Field(text, &text)]).next().unwrap();
    assert_eq!(label, *field.1);
    println!("{label}");
}
