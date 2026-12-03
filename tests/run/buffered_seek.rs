use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};

fn byte(reader: &mut impl Read) -> u8 {
    let mut value = [0];
    reader.read_exact(&mut value).unwrap();
    value[0]
}

fn main() {
    let mut reader = BufReader::with_capacity(4, Cursor::new(b"abcdef"));
    assert_eq!(byte(&mut reader), b'a');
    assert_eq!(reader.get_ref().position(), 4);
    assert_eq!(reader.stream_position().unwrap(), 1);
    assert_eq!(reader.buffer(), b"bcd");
    reader.seek_relative(2).unwrap();
    assert_eq!(reader.buffer(), b"d");
    reader.seek_relative(-3).unwrap();
    assert_eq!(reader.buffer(), b"abcd");
    assert_eq!(reader.seek(SeekFrom::Current(1)).unwrap(), 1);
    assert!(reader.buffer().is_empty());
    assert_eq!(byte(&mut reader), b'b');
    let saved = reader.buffer().to_vec();
    assert!(reader.seek(SeekFrom::Current(-100)).is_err());
    assert_eq!(reader.buffer(), saved.as_slice());
    assert!(reader.seek(SeekFrom::Current(i64::MIN)).is_err());
    assert!(reader.buffer().is_empty());
    assert_eq!(reader.stream_position().unwrap(), 2);
    assert_eq!(byte(&mut reader), b'c');
    assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 5);
    assert_eq!(byte(&mut reader), b'f');
    reader.rewind().unwrap();
    println!("{}", byte(&mut reader));
}
