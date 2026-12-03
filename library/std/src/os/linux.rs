//! Filesystem and networking extensions for Linux.

#[deprecated(note = "use libc for platform C types")]
pub mod raw {
    pub use crate::os::unix::raw::{
        blkcnt_t, blksize_t, dev_t, ino_t, mode_t, nlink_t, off_t, pthread_t, time_t,
    };

    /// The GNU/Linux x86-64 stat record.
    #[repr(C)]
    #[derive(Clone)]
    pub struct stat {
        pub st_dev: u64,
        pub st_ino: u64,
        pub st_nlink: u64,
        pub st_mode: u32,
        pub st_uid: u32,
        pub st_gid: u32,
        pub __pad0: i32,
        pub st_rdev: u64,
        pub st_size: i64,
        pub st_blksize: i64,
        pub st_blocks: i64,
        pub st_atime: i64,
        pub st_atime_nsec: i64,
        pub st_mtime: i64,
        pub st_mtime_nsec: i64,
        pub st_ctime: i64,
        pub st_ctime_nsec: i64,
        pub __unused: [i64; 3],
    }
}

pub mod fs {
    use super::raw::stat;
    use crate::fs::Metadata;

    macro_rules! metadata_ext {
        ($($field:ident: $ty:ty),+ $(,)?) => {
            /// Accessors for fields of the Linux stat record.
            pub trait MetadataExt {
                #[deprecated(note = "use the metadata accessor methods")]
                fn as_raw_stat(&self) -> &stat;
                $(fn $field(&self) -> $ty;)+
            }

            impl MetadataExt for Metadata {
                fn as_raw_stat(&self) -> &stat {
                    // SAFETY: Metadata keeps the initialized stat bytes in
                    // storage with the record's native size and alignment.
                    unsafe { &*self.native.as_ptr().cast::<stat>() }
                }

                $(fn $field(&self) -> $ty { self.as_raw_stat().$field as $ty })+
            }
        };
    }

    metadata_ext! {
        st_dev: u64,
        st_ino: u64,
        st_mode: u32,
        st_nlink: u64,
        st_uid: u32,
        st_gid: u32,
        st_rdev: u64,
        st_size: u64,
        st_atime: i64,
        st_atime_nsec: i64,
        st_mtime: i64,
        st_mtime_nsec: i64,
        st_ctime: i64,
        st_ctime_nsec: i64,
        st_blksize: u64,
        st_blocks: u64,
    }
}

pub mod net {
    use crate::io::{Error, ErrorKind, Result};
    use crate::os::unix::net::SocketAddr;

    mod sealed {
        pub trait Sealed {}
        impl Sealed for crate::os::unix::net::SocketAddr {}
        impl Sealed for crate::net::TcpStream {}
    }

    /// Abstract namespace addresses for Unix-domain sockets.
    pub trait SocketAddrExt: sealed::Sealed {
        fn from_abstract_name<N: AsRef<[u8]>>(name: N) -> Result<SocketAddr>;
        fn as_abstract_name(&self) -> Option<&[u8]>;
    }

    impl SocketAddrExt for SocketAddr {
        fn from_abstract_name<N: AsRef<[u8]>>(name: N) -> Result<SocketAddr> {
            let name = name.as_ref();
            // sockaddr_un reserves one of its 108 path bytes for the
            // prefix that identifies the Linux abstract namespace.
            if name.len() > 107 {
                return Err(Error::new(ErrorKind::InvalidInput, "abstract socket name is too long"));
            }
            Ok(SocketAddr::from_native(name, true))
        }

        fn as_abstract_name(&self) -> Option<&[u8]> {
            self.abstract_name()
        }
    }

    /// Linux-specific options for TCP streams.
    pub trait TcpStreamExt: sealed::Sealed {
        fn set_quickack(&self, quickack: bool) -> Result<()>;
        fn quickack(&self) -> Result<bool>;
    }
}
