trait Visit<'a> {
    type Output: 'a;

    fn simd(&mut self) -> Option<&mut dyn Simd<'a, Output = Self::Output>> {
        None
    }

    fn visit(&mut self, value: u32) -> Self::Output;
}

trait Simd<'a>: Visit<'a> {
    fn visit_wide(&mut self, value: u32) -> Self::Output;
}

struct Counter<'check, 'data> {
    count: &'check mut u32,
    data: &'data str,
}

impl<'a> Visit<'a> for Counter<'_, '_> {
    type Output = Result<(), String>;

    fn simd(&mut self) -> Option<&mut dyn Simd<'a, Output = Self::Output>> {
        Some(self)
    }

    fn visit(&mut self, value: u32) -> Self::Output {
        *self.count += value + self.data.len() as u32;
        Ok(())
    }
}

impl<'a> Simd<'a> for Counter<'_, '_> {
    fn visit_wide(&mut self, value: u32) -> Self::Output {
        self.visit(value)
    }
}

struct Forward<V>(V);

impl<'a, V: Visit<'a>> Visit<'a> for Forward<V> {
    type Output = V::Output;

    fn simd(&mut self) -> Option<&mut dyn Simd<'a, Output = Self::Output>> {
        self.0.simd()
    }

    fn visit(&mut self, value: u32) -> Self::Output {
        self.0.visit(value)
    }
}

fn validator<'owner, 'check, 'data: 'check>(
    count: &'check mut u32,
    data: &'data str,
) -> impl Visit<'owner, Output = Result<(), String>> + 'check {
    Forward(Counter { count, data })
}

struct Observer<'data> {
    count: u32,
    data: &'data str,
}

impl Observer<'_> {
    fn validator(&mut self) -> impl Visit<'_, Output = Result<(), String>> {
        validator(&mut self.count, self.data)
    }

    fn observe(&mut self, value: u32) -> Result<(), String> {
        self.validator().simd().unwrap().visit_wide(value)
    }
}

fn main() {
    let input = String::from("input");
    let mut observer = Observer {
        count: 0,
        data: &input,
    };
    observer.observe(37).unwrap();
    assert_eq!(observer.count, 42);
    println!("{}", observer.count);
}
