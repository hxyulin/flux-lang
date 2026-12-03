fn append(text: &mut String) -> Result<&mut String, ()> {
    text.push('+');
    Ok(text)
}

fn update(text: &mut String, use_append: bool) -> Result<(), ()> {
    match use_append {
        true => append(text)?,
        false => text,
    };
    text.push('.');
    Ok(())
}

fn main() {
    let mut text = String::new();
    update(&mut text, true).unwrap();
    update(&mut text, false).unwrap();
    println!("{text}");
}
