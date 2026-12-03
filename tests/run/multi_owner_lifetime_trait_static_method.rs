struct Node<'a, 'input: 'a> {
    text: &'a &'input str,
}

trait Decode<'a, 'input: 'a>: Sized {
    fn parse(node: Node<'a, 'input>, value: &'a str) -> Option<Self>;
}

impl<'a, 'input: 'a> Decode<'a, 'input> for &'a str {
    fn parse(node: Node<'a, 'input>, value: &'a str) -> Option<Self> {
        if node.text.is_empty() {
            None
        } else {
            Some(value)
        }
    }
}

fn main() {
    let content = String::from("node");
    let text = content.as_str();
    let value = String::from("attribute");
    let parsed: &str = Decode::parse(Node { text: &text }, value.as_str()).unwrap();
    println!("{parsed}");
}
