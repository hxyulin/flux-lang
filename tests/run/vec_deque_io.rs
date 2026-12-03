use std::collections::VecDeque;
use std::io::{BufRead, ErrorKind, IoSlice, Read, Write};

fn split_queue() -> VecDeque<u8> {
    let mut queue = VecDeque::with_capacity(4);
    queue.extend([1, 2, 3, 4]);
    assert_eq!(queue.pop_front(), Some(1));
    assert_eq!(queue.pop_front(), Some(2));
    queue.extend([5, 6]);
    assert_eq!(queue.as_slices(), (&[3, 4][..], &[5, 6][..]));
    queue
}

fn main() {
    let mut queue = split_queue();
    let mut bytes = [0; 4];
    assert_eq!(queue.read(&mut bytes).unwrap(), 2);
    assert_eq!(bytes, [3, 4, 0, 0]);
    assert_eq!(queue.fill_buf().unwrap(), &[5, 6]);
    queue.consume(1);
    assert_eq!(queue.pop_front(), Some(6));

    let mut queue = split_queue();
    queue.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [3, 4, 5, 6]);
    let mut queue = split_queue();
    let mut too_long = [7; 5];
    let error = queue.read_exact(&mut too_long).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    assert_eq!(too_long, [7; 5]);
    assert!(queue.is_empty());

    queue.write_all(b"ab").unwrap();
    let buffers = [IoSlice::new(b"c"), IoSlice::new(b""), IoSlice::new(b"de")];
    assert_eq!(queue.write_vectored(&buffers).unwrap(), 3);
    queue.flush().unwrap();
    let mut contents = vec![b'>'];
    assert_eq!(queue.read_to_end(&mut contents).unwrap(), 5);
    assert_eq!(contents, b">abcde");

    queue.write_all(&[0xff]).unwrap();
    let mut text = String::from("prefix:");
    assert_eq!(queue.read_to_string(&mut text).unwrap_err().kind(), ErrorKind::InvalidData);
    assert!(queue.is_empty());
    queue.write_all(b"queue").unwrap();
    assert_eq!(queue.read_to_string(&mut text).unwrap(), 5);
    println!("{text}");
}
