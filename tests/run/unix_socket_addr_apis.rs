#[cfg(unix)]
fn main() {
    use std::fs::{self, File};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::fchown;
    use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = PathBuf::from("/tmp").join(format!("flux-uds-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let cleanup = Cleanup(root);
    let file = File::create(cleanup.0.join("file")).unwrap();
    fchown(&file, None, None).unwrap();

    let stream_address = SocketAddr::from_pathname(cleanup.0.join("listen")).unwrap();
    let listener = UnixListener::bind_addr(&stream_address).unwrap();
    let local = listener.local_addr().unwrap();
    assert_eq!(local.as_pathname(), stream_address.as_pathname());
    let mut client = UnixStream::connect_addr(&stream_address).unwrap();
    let mut incoming = (&listener).into_iter();
    assert_eq!(incoming.size_hint(), (usize::MAX, None));
    let mut accepted = incoming.next().unwrap().unwrap();
    let timeout = Duration::from_secs(2);
    client.set_write_timeout(Some(timeout)).unwrap();
    accepted.set_read_timeout(Some(timeout)).unwrap();
    assert_eq!(client.write_timeout().unwrap(), Some(timeout));
    assert_eq!(accepted.read_timeout().unwrap(), Some(timeout));
    client.write_all(b"stream").unwrap();
    let mut bytes = [0u8; 6];
    accepted.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"stream");
    accepted.set_read_timeout(None).unwrap();
    assert_eq!(accepted.read_timeout().unwrap(), None);

    let a_addr = SocketAddr::from_pathname(cleanup.0.join("a")).unwrap();
    let b_addr = SocketAddr::from_pathname(cleanup.0.join("b")).unwrap();
    let a = UnixDatagram::bind_addr(&a_addr).unwrap();
    let b = UnixDatagram::bind_addr(&b_addr).unwrap();
    b.set_read_timeout(Some(timeout)).unwrap();
    a.set_write_timeout(Some(timeout)).unwrap();
    assert_eq!(b.read_timeout().unwrap(), Some(timeout));
    assert_eq!(a.write_timeout().unwrap(), Some(timeout));
    let err = b.set_read_timeout(Some(Duration::ZERO)).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(a.send_to_addr(b"packet", &b_addr).unwrap(), 6);
    let (len, source) = b.recv_from(&mut bytes).unwrap();
    assert_eq!(len, 6);
    assert_eq!(source.as_pathname(), a_addr.as_pathname());
    assert_eq!(&bytes, b"packet");
    b.connect_addr(&source).unwrap();
    b.send(b"return").unwrap();
    assert_eq!(a.recv_from(&mut bytes).unwrap().0, 6);
    assert_eq!(&bytes, b"return");
    println!("Unix stream and datagram addresses");
}

#[cfg(not(unix))]
fn main() {}
