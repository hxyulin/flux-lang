use std::io::{self, ErrorKind, Read, Write};
use std::net::{Incoming, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::time::Duration;

#[allow(deprecated)]
fn main() -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_ttl(37)?;
    assert_eq!(listener.ttl()?, 37);
    assert!(listener.take_error()?.is_none());
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
    let mut incoming: Incoming<'_> = listener.incoming();
    let mut server = incoming.next().unwrap()?;
    listener.set_nonblocking(true)?;
    assert_eq!(
        incoming.next().unwrap().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false)?;
    assert_eq!(
        TcpStream::connect_timeout(&address, Duration::ZERO)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert!(client.read_timeout()?.is_none());
    assert_eq!(
        client
            .set_read_timeout(Some(Duration::ZERO))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    client.set_read_timeout(Some(Duration::from_millis(20)))?;
    assert!(client.read_timeout()?.unwrap() >= Duration::from_millis(20));
    let mut byte = [0];
    let timeout = client.read(&mut byte).unwrap_err().kind();
    assert!(timeout == ErrorKind::WouldBlock || timeout == ErrorKind::TimedOut);
    client.set_read_timeout(None)?;
    assert!(client.read_timeout()?.is_none());
    client.set_write_timeout(Some(Duration::from_nanos(1)))?;
    assert!(!client.write_timeout()?.unwrap().is_zero());
    client.set_write_timeout(None)?;
    assert!(client.write_timeout()?.is_none());
    client.set_nodelay(true)?;
    assert!(client.nodelay()?);
    client.set_nodelay(false)?;
    assert!(!client.nodelay()?);
    client.set_ttl(42)?;
    assert_eq!(client.ttl()?, 42);
    assert!(client.take_error()?.is_none());
    client.write_all(b"hello")?;
    client.shutdown(Shutdown::Write)?;
    let mut received = Vec::new();
    server.read_to_end(&mut received)?;
    assert_eq!(received.as_slice(), b"hello");

    let v4 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    assert!(v4.read_timeout()?.is_none());
    assert!(v4.write_timeout()?.is_none());
    v4.set_read_timeout(Some(Duration::from_millis(20)))?;
    v4.set_write_timeout(Some(Duration::from_secs(1)))?;
    assert!(v4.read_timeout()?.unwrap() >= Duration::from_millis(20));
    assert!(v4.write_timeout()?.unwrap() >= Duration::from_secs(1));
    v4.set_read_timeout(None)?;
    v4.set_write_timeout(None)?;
    assert!(v4.read_timeout()?.is_none());
    assert!(v4.write_timeout()?.is_none());
    v4.set_ttl(44)?;
    assert_eq!(v4.ttl()?, 44);
    v4.set_broadcast(true)?;
    assert!(v4.broadcast()?);
    v4.set_broadcast(false)?;
    assert!(!v4.broadcast()?);
    v4.set_multicast_loop_v4(false)?;
    assert!(!v4.multicast_loop_v4()?);
    v4.set_multicast_loop_v4(true)?;
    assert!(v4.multicast_loop_v4()?);
    v4.set_multicast_ttl_v4(47)?;
    assert_eq!(v4.multicast_ttl_v4()?, 47);
    assert_eq!(
        v4.set_multicast_ttl_v4(256).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(v4.take_error()?.is_none());
    let multicast = Ipv4Addr::new(239, 17, 29, 47);
    v4.join_multicast_v4(&multicast, &Ipv4Addr::LOCALHOST)?;
    v4.leave_multicast_v4(&multicast, &Ipv4Addr::LOCALHOST)?;

    if let Ok(v6) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) {
        v6.set_multicast_loop_v6(false)?;
        assert!(!v6.multicast_loop_v6()?);
        v6.set_multicast_loop_v6(true)?;
        assert!(v6.multicast_loop_v6()?);
        let group = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x114);
        let joined = v6.join_multicast_v6(&group, 1);
        println!(
            "IPv6 membership {:?}",
            joined.as_ref().err().map(|e| e.kind())
        );
        if joined.is_ok() {
            v6.leave_multicast_v6(&group, 1)?;
        }
    }

    if let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
        let _ = v6.only_v6()?;
        if v6.set_only_v6(true).is_ok() {
            assert!(v6.only_v6()?);
        }
    }

    let (datagram, _peer) = UnixDatagram::pair()?;
    assert!(datagram.take_error()?.is_none());
    datagram.shutdown(Shutdown::Write)?;
    let (stream, _peer) = UnixStream::pair()?;
    assert!(stream.take_error()?.is_none());
    println!(
        "{:?} {} {}",
        received,
        listener.ttl()?,
        v4.multicast_ttl_v4()?
    );
    Ok(())
}
