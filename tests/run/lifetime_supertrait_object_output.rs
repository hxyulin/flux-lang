struct Token<'a>(&'a str);

trait Visit<'a> {
    type Output: 'a;

    fn visit(&mut self, token: &Token<'a>) -> Self::Output;

    fn extended(&mut self) -> Option<&mut dyn Extended<'a, Output = Self::Output>> {
        None
    }
}

trait Extended<'a>: Visit<'a> {
    fn visit_pair(&mut self, first: &Token<'a>, second: &Token<'a>) -> Self::Output;
}

struct Reader;

impl<'a> Visit<'a> for Reader {
    type Output = &'a str;

    fn visit(&mut self, token: &Token<'a>) -> Self::Output {
        token.0
    }

    fn extended(&mut self) -> Option<&mut dyn Extended<'a, Output = Self::Output>> {
        Some(self)
    }
}

impl<'a> Extended<'a> for Reader {
    fn visit_pair(&mut self, first: &Token<'a>, _second: &Token<'a>) -> Self::Output {
        self.visit(first)
    }
}

struct Adapter<'a, V>(&'a mut V);

impl<'a, V: Visit<'a>> Visit<'a> for Adapter<'_, V> {
    type Output = V::Output;

    fn visit(&mut self, token: &Token<'a>) -> Self::Output {
        self.0.visit(token)
    }

    fn extended(&mut self) -> Option<&mut dyn Extended<'a, Output = Self::Output>> {
        self.0.extended()
    }
}

fn visit_any<'a, V: Visit<'a> + ?Sized>(visitor: &mut V, token: &Token<'a>) -> V::Output {
    visitor.extended().unwrap().visit_pair(token, token)
}

fn main() {
    let text = String::from("token");
    let token = Token(text.as_str());
    let mut reader = Reader;
    let result = visit_any(&mut Adapter(&mut reader), &token);
    assert_eq!(result, "token");
    println!("{result}");
}
