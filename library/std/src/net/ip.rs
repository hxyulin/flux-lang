//! TCP and UDP sockets backed by the native IPv4 and IPv6 interfaces.
use super::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6, native};
use super::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use crate::fs::File;
use crate::io::{Error, ErrorKind, Read, Result, Write};
use crate::os::fd::AsRawFd;
use crate::time::Duration;

const AF_INET: i32 = 2;
#[cfg(target_os = "macos")]
const AF_INET6: i32 = 30;
#[cfg(target_os = "linux")]
const AF_INET6: i32 = 10;
const STREAM: i32 = 1;
const DATAGRAM: i32 = 2;
const IPPROTO_IP: i32 = 0;
const IPPROTO_TCP: i32 = 6;
const IPPROTO_IPV6: i32 = 41;
const TCP_NODELAY: i32 = 1;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const TCP_QUICKACK: i32 = 12;
#[cfg(target_os = "macos")]
const IP_TTL: i32 = 4;
#[cfg(target_os = "linux")]
const IP_TTL: i32 = 2;
#[cfg(target_os = "macos")]
const SO_BROADCAST: i32 = 0x20;
#[cfg(target_os = "linux")]
const SO_BROADCAST: i32 = 6;
#[cfg(target_os = "macos")]
const IP_MULTICAST_TTL: i32 = 10;
#[cfg(target_os = "linux")]
const IP_MULTICAST_TTL: i32 = 33;
#[cfg(target_os = "macos")]
const IP_MULTICAST_LOOP: i32 = 11;
#[cfg(target_os = "linux")]
const IP_MULTICAST_LOOP: i32 = 34;
#[cfg(target_os = "macos")]
const IP_ADD_MEMBERSHIP: i32 = 12;
#[cfg(target_os = "linux")]
const IP_ADD_MEMBERSHIP: i32 = 35;
#[cfg(target_os = "macos")]
const IP_DROP_MEMBERSHIP: i32 = 13;
#[cfg(target_os = "linux")]
const IP_DROP_MEMBERSHIP: i32 = 36;
#[cfg(target_os = "macos")]
const IPV6_MULTICAST_LOOP: i32 = 11;
#[cfg(target_os = "linux")]
const IPV6_MULTICAST_LOOP: i32 = 19;
#[cfg(target_os = "macos")]
const IPV6_JOIN_GROUP: i32 = 12;
#[cfg(target_os = "linux")]
const IPV6_JOIN_GROUP: i32 = 20;
#[cfg(target_os = "macos")]
const IPV6_LEAVE_GROUP: i32 = 13;
#[cfg(target_os = "linux")]
const IPV6_LEAVE_GROUP: i32 = 21;
#[cfg(target_os = "macos")]
const IPV6_ONLY: i32 = 27;
#[cfg(target_os = "linux")]
const IPV6_ONLY: i32 = 26;
const INET_LEN: usize = 16;
const INET6_LEN: usize = 28;

#[repr(align(8))]
struct Address([u8; INET6_LEN]);

impl Address {
    fn encode(addr: SocketAddr) -> (i32, Self, u32) {
        let mut bytes = [0; INET6_LEN];
        bytes[2..4].copy_from_slice(&addr.port().to_be_bytes());
        let (family, len) = match addr {
            SocketAddr::V4(addr) => {
                bytes[4..8].copy_from_slice(&addr.ip().octets());
                (AF_INET, INET_LEN)
            }
            SocketAddr::V6(addr) => {
                bytes[4..8].copy_from_slice(&addr.flowinfo().to_ne_bytes());
                bytes[8..24].copy_from_slice(&addr.ip().octets());
                bytes[24..28].copy_from_slice(&addr.scope_id().to_ne_bytes());
                (AF_INET6, INET6_LEN)
            }
        };
        #[cfg(target_os = "macos")]
        {
            bytes[0] = len as u8;
            bytes[1] = family as u8;
        }
        #[cfg(target_os = "linux")]
        bytes[..2].copy_from_slice(&(family as u16).to_ne_bytes());
        (family, Self(bytes), len as u32)
    }

    fn decode(&self, len: u32) -> Result<SocketAddr> {
        decode_address(&self.0[..(len as usize).min(self.0.len())])
    }
}

pub(super) fn decode_address(bytes: &[u8]) -> Result<SocketAddr> {
    if bytes.len() < 4 {
        return Err(invalid_address());
    }
    #[cfg(target_os = "macos")]
    let family = bytes[1] as i32;
    #[cfg(target_os = "linux")]
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]) as i32;
    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
    match family {
        AF_INET if bytes.len() >= INET_LEN => {
            let ip = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
            Ok(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        AF_INET6 if bytes.len() >= INET6_LEN => {
            let mut ip = [0; 16];
            ip.copy_from_slice(&bytes[8..24]);
            let flow = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let scope = u32::from_ne_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip),
                port,
                flow,
                scope,
            )))
        }
        _ => Err(invalid_address()),
    }
}

fn invalid_address() -> Error {
    Error::new(ErrorKind::InvalidInput, "invalid IP socket address")
}

fn try_addresses<A: ToSocketAddrs, T>(
    addresses: A,
    mut operation: impl FnMut(SocketAddr) -> Result<T>,
) -> Result<T> {
    let mut error = no_addresses();
    for address in addresses.to_socket_addrs()? {
        match operation(address) {
            Ok(result) => return Ok(result),
            Err(failure) => error = failure,
        }
    }
    Err(error)
}

fn no_addresses() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "could not resolve to any addresses",
    )
}

fn bind_file(addr: SocketAddr, kind: i32) -> Result<File> {
    let (family, address, len) = Address::encode(addr);
    let file = native::socket_file(family, kind)?;
    // SAFETY: the file owns this socket and address contains len initialized bytes.
    native::status(unsafe { native::bind(file.as_raw_fd(), address.0.as_ptr(), len) })?;
    Ok(file)
}

fn connect(fd: i32, addr: SocketAddr) -> Result<()> {
    let (_, address, len) = Address::encode(addr);
    // SAFETY: the caller keeps the socket live and address contains len initialized bytes.
    native::status(unsafe { native::connect(fd, address.0.as_ptr(), len) })
}

fn socket_addr(fd: i32, peer: bool) -> Result<SocketAddr> {
    let mut address = Address([0; INET6_LEN]);
    let mut len = INET6_LEN as u32;
    // SAFETY: the socket remains live and both output locations are writable.
    let status = unsafe {
        if peer {
            native::getpeername(fd, address.0.as_mut_ptr(), &mut len)
        } else {
            native::getsockname(fd, address.0.as_mut_ptr(), &mut len)
        }
    };
    native::status(status)?;
    address.decode(len)
}

fn receive(fd: i32, buf: &mut [u8], flags: i32) -> Result<usize> {
    // SAFETY: the caller keeps the socket live and buf is writable.
    native::byte_count(unsafe { native::recv(fd, buf.as_mut_ptr(), buf.len(), flags) })
}

fn send(fd: i32, buf: &[u8]) -> Result<usize> {
    // SAFETY: the caller keeps the socket live and buf is readable.
    native::byte_count(unsafe { native::send(fd, buf.as_ptr(), buf.len(), native::NO_SIGNAL) })
}

macro_rules! ip_socket {
    ($name:ident) => {
        impl $name {
            /// Returns the socket's local address.
            pub fn local_addr(&self) -> Result<SocketAddr> {
                socket_addr(self.as_raw_fd(), false)
            }

            /// Selects blocking or nonblocking mode.
            pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
                native::set_nonblocking(self.as_raw_fd(), nonblocking)
            }

            /// Sets the IP time-to-live value.
            pub fn set_ttl(&self, ttl: u32) -> Result<()> {
                native::set_int_option(self.as_raw_fd(), IPPROTO_IP, IP_TTL, ttl as i32)
            }

            /// Returns the IP time-to-live value.
            pub fn ttl(&self) -> Result<u32> {
                Ok(native::get_int_option(self.as_raw_fd(), IPPROTO_IP, IP_TTL)? as u32)
            }
        }
        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field("fd", &self.as_raw_fd())
                    .finish()
            }
        }
    };
}
ip_socket!(TcpListener);
ip_socket!(TcpStream);
ip_socket!(UdpSocket);

impl TcpListener {
    /// Binds a listening socket to the first address that succeeds.
    pub fn bind<A: ToSocketAddrs>(addresses: A) -> Result<Self> {
        try_addresses(addresses, |addr| {
            let file = bind_file(addr, STREAM)?;
            // SAFETY: this socket was just bound and the file keeps it live.
            native::status(unsafe { native::listen(file.as_raw_fd(), 128) })?;
            Ok(Self { file })
        })
    }

    /// Accepts a connection and returns the stream and remote address.
    pub fn accept(&self) -> Result<(TcpStream, SocketAddr)> {
        let mut address = Address([0; INET6_LEN]);
        let mut len = INET6_LEN as u32;
        // SAFETY: self keeps the listener live, and address and len are writable.
        let file =
            unsafe { native::accept_file(self.as_raw_fd(), address.0.as_mut_ptr(), &mut len) }?;
        Ok((TcpStream { file }, address.decode(len)?))
    }

    /// Accepts successive connections on this listener.
    pub fn incoming(&self) -> Incoming<'_> {
        Incoming { listener: self }
    }

    #[deprecated(since = "1.16.0", note = "this option can only be set before the socket is bound")]
    pub fn set_only_v6(&self, only_v6: bool) -> Result<()> {
        native::set_int_option(self.as_raw_fd(), IPPROTO_IPV6, IPV6_ONLY, only_v6 as i32)
    }

    #[deprecated(since = "1.16.0", note = "this option can only be set before the socket is bound")]
    pub fn only_v6(&self) -> Result<bool> {
        Ok(native::get_int_option(self.as_raw_fd(), IPPROTO_IPV6, IPV6_ONLY)? != 0)
    }
}

/// An iterator over future connections accepted by a TCP listener.
#[derive(Debug)]
pub struct Incoming<'a> {
    listener: &'a TcpListener,
}

impl Iterator for Incoming<'_> {
    type Item = Result<TcpStream>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.listener.accept().map(|(stream, _)| stream))
    }
}

impl core::iter::FusedIterator for Incoming<'_> {}

macro_rules! socket_timeouts {
    ($socket:ident) => {
        impl $socket {
            pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
                native::set_timeout(self.as_raw_fd(), native::RECEIVE_TIMEOUT, timeout)
            }

            pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<()> {
                native::set_timeout(self.as_raw_fd(), native::SEND_TIMEOUT, timeout)
            }

            pub fn read_timeout(&self) -> Result<Option<Duration>> {
                native::timeout(self.as_raw_fd(), native::RECEIVE_TIMEOUT)
            }

            pub fn write_timeout(&self) -> Result<Option<Duration>> {
                native::timeout(self.as_raw_fd(), native::SEND_TIMEOUT)
            }
        }
    };
}
socket_timeouts!(TcpStream);
socket_timeouts!(UdpSocket);

impl TcpStream {
    /// Connects to the first resolved address that accepts the connection.
    pub fn connect<A: ToSocketAddrs>(addresses: A) -> Result<Self> {
        try_addresses(addresses, |addr| {
            let (family, _, _) = Address::encode(addr);
            let file = native::socket_file(family, STREAM)?;
            connect(file.as_raw_fd(), addr)?;
            Ok(Self { file })
        })
    }

    /// Connects to a socket address within the supplied duration.
    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> Result<Self> {
        if timeout.is_zero() {
            return Err(native::zero_timeout());
        }
        let (family, _, _) = Address::encode(*addr);
        let file = native::socket_file(family, STREAM)?;
        let fd = file.as_raw_fd();
        native::set_nonblocking(fd, true)?;
        let connected = connect(fd, *addr);
        native::set_nonblocking(fd, false)?;
        match connected {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(native::IN_PROGRESS) => {
                native::wait_for_connect(fd, timeout)?;
            }
            Err(error) => return Err(error),
        }
        Ok(Self { file })
    }

    /// Returns the connected peer's address.
    pub fn peer_addr(&self) -> Result<SocketAddr> {
        socket_addr(self.as_raw_fd(), true)
    }

    /// Shuts down the requested halves of the connection.
    pub fn shutdown(&self, how: Shutdown) -> Result<()> {
        native::shutdown_socket(self.as_raw_fd(), how)
    }

    /// Sets whether TCP sends small writes without waiting to coalesce them.
    pub fn set_nodelay(&self, nodelay: bool) -> Result<()> {
        native::set_int_option(self.as_raw_fd(), IPPROTO_TCP, TCP_NODELAY, nodelay as i32)
    }

    /// Returns the TCP_NODELAY setting.
    pub fn nodelay(&self) -> Result<bool> {
        Ok(native::get_int_option(self.as_raw_fd(), IPPROTO_TCP, TCP_NODELAY)? != 0)
    }

    /// Reads bytes without advancing the receive queue.
    pub fn peek(&self, buf: &mut [u8]) -> Result<usize> {
        receive(self.as_raw_fd(), buf, native::PEEK)
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl crate::os::linux::net::TcpStreamExt for TcpStream {
    fn set_quickack(&self, quickack: bool) -> Result<()> {
        native::set_int_option(self.as_raw_fd(), IPPROTO_TCP, TCP_QUICKACK, quickack as i32)
    }

    fn quickack(&self) -> Result<bool> {
        Ok(native::get_int_option(self.as_raw_fd(), IPPROTO_TCP, TCP_QUICKACK)? != 0)
    }
}

impl Read for &TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        receive(self.as_raw_fd(), buf, 0)
    }
}
impl Read for TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (&*self).read(buf)
    }
}
impl Write for &TcpStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        send(self.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
impl Write for TcpStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        (&*self).write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn set_ipv4_multicast_option(fd: i32, option: i32, value: u8) -> Result<()> {
    #[cfg(target_os = "macos")]
    return native::set_option(fd, IPPROTO_IP, option, &[value]);
    #[cfg(target_os = "linux")]
    return native::set_int_option(fd, IPPROTO_IP, option, value as i32);
}

fn ipv4_multicast_option(fd: i32, option: i32) -> Result<u32> {
    #[cfg(target_os = "macos")]
    let value = native::get_option::<1>(fd, IPPROTO_IP, option)?[0] as u32;
    #[cfg(target_os = "linux")]
    let value = native::get_int_option(fd, IPPROTO_IP, option)? as u32;
    Ok(value)
}

impl UdpSocket {
    /// Allows the socket to send broadcast datagrams.
    pub fn set_broadcast(&self, broadcast: bool) -> Result<()> {
        native::set_int_option(self.as_raw_fd(), native::SOL_SOCKET, SO_BROADCAST, broadcast as i32)
    }

    /// Returns whether broadcast datagrams may be sent.
    pub fn broadcast(&self) -> Result<bool> {
        Ok(native::get_int_option(self.as_raw_fd(), native::SOL_SOCKET, SO_BROADCAST)? != 0)
    }

    /// Sets whether IPv4 multicast datagrams are delivered to local listeners.
    pub fn set_multicast_loop_v4(&self, enabled: bool) -> Result<()> {
        set_ipv4_multicast_option(self.as_raw_fd(), IP_MULTICAST_LOOP, enabled as u8)
    }

    /// Returns whether IPv4 multicast datagrams are delivered locally.
    pub fn multicast_loop_v4(&self) -> Result<bool> {
        Ok(ipv4_multicast_option(self.as_raw_fd(), IP_MULTICAST_LOOP)? != 0)
    }

    /// Sets the IPv4 multicast time-to-live value.
    pub fn set_multicast_ttl_v4(&self, ttl: u32) -> Result<()> {
        let ttl = u8::try_from(ttl).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
        set_ipv4_multicast_option(self.as_raw_fd(), IP_MULTICAST_TTL, ttl)
    }

    /// Returns the IPv4 multicast time-to-live value.
    pub fn multicast_ttl_v4(&self) -> Result<u32> {
        ipv4_multicast_option(self.as_raw_fd(), IP_MULTICAST_TTL)
    }

    /// Sets whether IPv6 multicast datagrams are delivered to local listeners.
    pub fn set_multicast_loop_v6(&self, enabled: bool) -> Result<()> {
        native::set_int_option(self.as_raw_fd(), IPPROTO_IPV6, IPV6_MULTICAST_LOOP, enabled as i32)
    }

    /// Returns whether IPv6 multicast datagrams are delivered locally.
    pub fn multicast_loop_v6(&self) -> Result<bool> {
        Ok(native::get_int_option(self.as_raw_fd(), IPPROTO_IPV6, IPV6_MULTICAST_LOOP)? != 0)
    }

    /// Joins the IPv4 multicast group on the selected interface.
    pub fn join_multicast_v4(&self, group: &Ipv4Addr, interface: &Ipv4Addr) -> Result<()> {
        self.multicast_v4_membership(IP_ADD_MEMBERSHIP, group, interface)
    }

    /// Leaves the IPv4 multicast group on the selected interface.
    pub fn leave_multicast_v4(&self, group: &Ipv4Addr, interface: &Ipv4Addr) -> Result<()> {
        self.multicast_v4_membership(IP_DROP_MEMBERSHIP, group, interface)
    }

    fn multicast_v4_membership(&self, option: i32, group: &Ipv4Addr, interface: &Ipv4Addr) -> Result<()> {
        let mut request = [0; 8];
        request[..4].copy_from_slice(&group.octets());
        request[4..].copy_from_slice(&interface.octets());
        native::set_option(self.as_raw_fd(), IPPROTO_IP, option, &request)
    }

    /// Joins the IPv6 multicast group on the selected interface index.
    pub fn join_multicast_v6(&self, group: &Ipv6Addr, interface: u32) -> Result<()> {
        self.multicast_v6_membership(IPV6_JOIN_GROUP, group, interface)
    }

    /// Leaves the IPv6 multicast group on the selected interface index.
    pub fn leave_multicast_v6(&self, group: &Ipv6Addr, interface: u32) -> Result<()> {
        self.multicast_v6_membership(IPV6_LEAVE_GROUP, group, interface)
    }

    fn multicast_v6_membership(&self, option: i32, group: &Ipv6Addr, interface: u32) -> Result<()> {
        let mut request = [0; 20];
        request[..16].copy_from_slice(&group.octets());
        request[16..].copy_from_slice(&interface.to_ne_bytes());
        native::set_option(self.as_raw_fd(), IPPROTO_IPV6, option, &request)
    }

    /// Binds a UDP socket to the first address that succeeds.
    pub fn bind<A: ToSocketAddrs>(addresses: A) -> Result<Self> {
        try_addresses(addresses, |addr| {
            let file = bind_file(addr, DATAGRAM)?;
            Ok(Self { file })
        })
    }

    /// Selects the remote peer for subsequent sends and receives.
    pub fn connect<A: ToSocketAddrs>(&self, addresses: A) -> Result<()> {
        try_addresses(addresses, |addr| connect(self.as_raw_fd(), addr))
    }

    /// Returns the connected peer's address.
    pub fn peer_addr(&self) -> Result<SocketAddr> {
        socket_addr(self.as_raw_fd(), true)
    }

    /// Sends a datagram to the first resolved address.
    pub fn send_to<A: ToSocketAddrs>(&self, buf: &[u8], addresses: A) -> Result<usize> {
        let addr = addresses
            .to_socket_addrs()?
            .next()
            .ok_or_else(no_addresses)?;
        let (_, address, len) = Address::encode(addr);
        // SAFETY: the owned socket and both input buffers are live and readable.
        native::byte_count(unsafe {
            native::sendto(
                self.as_raw_fd(),
                buf.as_ptr(),
                buf.len(),
                native::NO_SIGNAL,
                address.0.as_ptr(),
                len,
            )
        })
    }

    fn receive_from(&self, buf: &mut [u8], flags: i32) -> Result<(usize, SocketAddr)> {
        let mut address = Address([0; INET6_LEN]);
        let mut len = INET6_LEN as u32;
        // SAFETY: the socket stays live and all output buffers are writable.
        let count = native::byte_count(unsafe {
            native::recvfrom(
                self.as_raw_fd(),
                buf.as_mut_ptr(),
                buf.len(),
                flags,
                address.0.as_mut_ptr(),
                &mut len,
            )
        })?;
        Ok((count, address.decode(len)?))
    }

    /// Receives a datagram with its sender's address.
    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        self.receive_from(buf, 0)
    }

    /// Reads a datagram and its sender's address without consuming it.
    pub fn peek_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        self.receive_from(buf, native::PEEK)
    }

    /// Receives a datagram from the connected peer.
    pub fn recv(&self, buf: &mut [u8]) -> Result<usize> {
        receive(self.as_raw_fd(), buf, 0)
    }

    /// Reads a datagram from the connected peer without consuming it.
    pub fn peek(&self, buf: &mut [u8]) -> Result<usize> {
        receive(self.as_raw_fd(), buf, native::PEEK)
    }

    /// Sends a datagram to the connected peer.
    pub fn send(&self, buf: &[u8]) -> Result<usize> {
        send(self.as_raw_fd(), buf)
    }
}
