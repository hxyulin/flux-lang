use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};

const CONST_ARRAY: [u16; 3] = {
    let mut values = [1, 2, 3];
    let [first, _, last] = values.each_mut();
    *first = 5;
    *last = 7;
    let [first, middle, last] = values.each_ref();
    [*last, *middle, *first]
};

fn chunks() {
    assert_eq!(CONST_ARRAY, [7, 2, 5]);
    let mut values = [1u16, 2, 3, 4, 5, 6, 7];
    let mut chunks = values.chunks_exact(2);
    assert_eq!(chunks.next(), Some(&[1, 2][..]));
    assert_eq!(
        format!("{chunks:?}"),
        "ChunksExact { v: [3, 4, 5, 6], rem: [7], chunk_size: 2 }"
    );

    let mut chunks = values.chunks_exact_mut(2);
    let first = chunks.next().unwrap();
    let last = chunks.next_back().unwrap();
    let text = format!("{chunks:?}");
    let (address, fields) = text.split_once(", metadata: ").unwrap();
    assert!(address.starts_with("ChunksExactMut { v: Pointer { addr: 0x"));
    assert_eq!(
        fields,
        "2 }, rem: [7], chunk_size: 2, _marker: PhantomData<&mut u16> }"
    );
    first[0] = 10;
    last[1] = 60;
    chunks.into_remainder()[0] = 70;
    assert_eq!(values, [10, 2, 3, 4, 5, 60, 70]);

    let mut owned = [String::from("first"), String::from("last")];
    let [first, last] = owned.each_mut();
    first.push('!');
    last.push('?');
    assert_eq!(owned, ["first!", "last?"]);
    assert_eq!([(); 0].each_mut().len(), 0);
}

trait ReadSeek: Read + Seek {}
impl ReadSeek for Cursor<[u8; 4]> {}

fn boxed_seek() {
    let source: Box<dyn ReadSeek> = Box::new(Cursor::new([1, 2, 3, 4]));
    let mut reader = BufReader::new(source);
    let mut byte = [0];
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [1]);
    assert_eq!(reader.stream_position().unwrap(), 1);
    reader.seek_relative(1).unwrap();
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [3]);
    assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 3);
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [4]);
    reader.rewind().unwrap();
    assert_eq!(reader.stream_position().unwrap(), 0);
}

fn main() {
    chunks();
    boxed_seek();
    println!("{CONST_ARRAY:?}");
}
