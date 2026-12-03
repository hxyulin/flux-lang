#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(deprecated)]
fn main() {
    use std::net::{TcpListener, TcpStream};
    use std::os::linux::fs::MetadataExt;
    use std::os::linux::net::{SocketAddrExt, TcpStreamExt};
    use std::os::linux::raw::stat;
    use std::os::unix::net::{SocketAddr, UnixDatagram};

    assert_eq!(core::mem::size_of::<stat>(), 144);
    assert_eq!(core::mem::align_of::<stat>(), 8);
    assert_eq!(core::mem::offset_of!(stat, st_size), 48);
    let path = std::env::temp_dir().join(format!("flux-metadata-{}", std::process::id()));
    std::fs::write(&path, b"meta").unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let raw = metadata.as_raw_stat().clone();
    assert_eq!(metadata.st_size(), 4);
    assert_eq!(raw.st_size, 4);
    assert_eq!(raw.st_ino, metadata.st_ino());
    assert_eq!(raw.st_mode, metadata.st_mode());
    assert_eq!(raw.st_mtime, metadata.st_mtime());
    assert_eq!(raw.st_mtime_nsec, metadata.st_mtime_nsec());
    assert!(metadata.st_blksize() > 0);

    let mut name = format!("flux-abstract-{}", std::process::id()).into_bytes();
    name.extend_from_slice(b"\0test");
    let address = SocketAddr::from_abstract_name(&name).unwrap();
    assert_eq!(address.as_abstract_name(), Some(name.as_slice()));
    assert_eq!(address.as_pathname(), None);
    assert!(!address.is_unnamed());
    assert_eq!(SocketAddr::from_abstract_name(b"").unwrap().as_abstract_name(), Some(&[][..]));
    assert!(SocketAddr::from_abstract_name([9u8; 107]).is_ok());
    assert_eq!(
        SocketAddr::from_abstract_name([9u8; 108]).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput,
    );
    let receiving = UnixDatagram::bind_addr(&address).unwrap();
    let sending = UnixDatagram::unbound().unwrap();
    sending.send_to_addr(b"socket", &address).unwrap();
    let mut data = [0u8; 6];
    let (length, _) = receiving.recv_from(&mut data).unwrap();
    assert_eq!(length, data.len());
    assert_eq!(&data, b"socket");
    assert_eq!(receiving.local_addr().unwrap().as_abstract_name(), Some(name.as_slice()));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    client.set_quickack(true).unwrap();
    server.set_quickack(false).unwrap();
    assert!(client.quickack().unwrap());
    assert!(!server.quickack().unwrap());
    println!("metadata, abstract Unix sockets, TCP quickack");
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {}
