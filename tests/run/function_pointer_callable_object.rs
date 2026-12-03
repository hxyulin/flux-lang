use std::io;

type ReadSymbols = fn(&[u8], &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<bool>;

struct Reader {
    read: ReadSymbols,
}

fn read_symbols(bytes: &[u8], visit: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<bool> {
    for name in bytes.split(|byte| *byte == 0) {
        visit(name)?;
    }
    Ok(!bytes.is_empty())
}

fn main() -> io::Result<()> {
    let reader = Reader { read: read_symbols };
    let mut sum = 0;
    assert!((reader.read)(b"one\0three", &mut |name| {
        sum += name.len();
        Ok(())
    })?);
    println!("{sum}");
    Ok(())
}
