trait Rule<'text> {
    type Item;

    fn parse(&mut self, text: &'text str) -> Option<Self::Item>;
}

struct Once(bool);

impl<'text> Rule<'text> for Once {
    type Item = &'text str;

    fn parse(&mut self, text: &'text str) -> Option<Self::Item> {
        if self.0 {
            None
        } else {
            self.0 = true;
            Some(text)
        }
    }
}

struct Items<'text, 'state, P> {
    text: &'text str,
    parser: &'state mut P,
}

impl<'text, P, R> Iterator for Items<'text, '_, P>
where
    P: Rule<'text, Item = R>,
{
    type Item = R;

    fn next(&mut self) -> Option<Self::Item> {
        self.parser.parse(self.text)
    }
}

fn extract(text: &str) -> &str {
    let mut parser = Once(false);
    let mut items = Items {
        text,
        parser: &mut parser,
    };
    let first = items.next().unwrap();
    assert!(items.next().is_none());
    first
}

fn main() {
    let text = String::from("import");
    println!("{}", extract(&text));
}
