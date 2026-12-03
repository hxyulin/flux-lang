use core::str::{Utf8Chunk, Utf8Chunks};

fn inspect(mut chunks: Utf8Chunks<'_>) {
    println!("{chunks:?}");
    let mut snapshot = chunks.clone();
    while let Some(chunk) = chunks.next() {
        let _: Utf8Chunk<'_> = chunk.clone();
        assert_eq!(Some(chunk.clone()), snapshot.next());
        println!("{:?} {:?} {chunk:?}", chunk.valid(), chunk.invalid());
    }
    assert_eq!(None, chunks.next());
    assert_eq!(None, snapshot.next());
}

fn main() {
    inspect(b"".utf8_chunks());
    inspect("a\n\"Ω中".as_bytes().utf8_chunks());
    inspect(b"\xf0\x9f\xa6\x80\xff!\xe2\x82X\xc0\x80one\xf1\x80\x80".utf8_chunks());
}
