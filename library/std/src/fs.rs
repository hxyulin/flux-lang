//! Byte-preserving Unix source-file reads and canonical paths.
use crate::alloc_crate::string::String;
use crate::alloc_crate::sync::Arc;
use crate::alloc_crate::vec::Vec;
use crate::ffi::OsString;
use crate::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use crate::path::{Path, PathBuf};
use crate::time::{SystemTime, Timespec};

mod native {
    #[cfg(target_os = "macos")]
    pub type Mode = u16;
    #[cfg(target_os = "linux")]
    pub type Mode = u32;
    unsafe extern "C" {
        pub fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
        pub fn read(fd: i32, buffer: *mut core::ffi::c_void, count: usize) -> isize;
        pub fn close(fd: i32) -> i32;
        pub fn write(fd: i32, buffer: *const core::ffi::c_void, count: usize) -> isize;
        pub fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
        pub fn ftruncate(fd: i32, length: i64) -> i32;
        pub fn fsync(fd: i32) -> i32;
        pub fn fcntl(fd: i32, command: i32, ...) -> i32;
        pub fn flock(fd: i32, operation: i32) -> i32;
        pub fn fchmod(fd: i32, mode: Mode) -> i32;
        #[cfg(target_os = "linux")]
        pub fn futimens(fd: i32, times: *const crate::time::Timespec) -> i32;
        pub fn chmod(path: *const core::ffi::c_char, mode: Mode) -> i32;
        pub fn chown(path: *const core::ffi::c_char, uid: u32, gid: u32) -> i32;
        pub fn lchown(path: *const core::ffi::c_char, uid: u32, gid: u32) -> i32;
        pub fn chroot(path: *const core::ffi::c_char) -> i32;
        pub fn mkdir(path: *const core::ffi::c_char, mode: Mode) -> i32;
        pub fn rmdir(path: *const core::ffi::c_char) -> i32;
        pub fn rename(from: *const core::ffi::c_char, to: *const core::ffi::c_char) -> i32;
        pub fn unlink(path: *const core::ffi::c_char) -> i32;
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        #[link_name = "stat$INODE64"]
        pub fn metadata_stat(path: *const core::ffi::c_char, buffer: *mut u8) -> i32;
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        #[link_name = "fstat$INODE64"]
        pub fn metadata_fstat(fd: i32, buffer: *mut u8) -> i32;
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        #[link_name = "stat"]
        pub fn metadata_stat(path: *const core::ffi::c_char, buffer: *mut u8) -> i32;
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        #[link_name = "fstat"]
        pub fn metadata_fstat(fd: i32, buffer: *mut u8) -> i32;
        pub fn stat(path: *const u8, buffer: *mut u8) -> i32;
        // Rust's std binds the extended version on macOS; the legacy one
        // finds a relative path's directory by walking its parents.
        #[cfg(target_os = "macos")]
        #[link_name = "realpath$DARWIN_EXTSN"]
        pub fn realpath(path: *const core::ffi::c_char, resolved: *mut core::ffi::c_char) -> *mut core::ffi::c_char;
        #[cfg(not(target_os = "macos"))]
        pub fn realpath(path: *const core::ffi::c_char, resolved: *mut core::ffi::c_char) -> *mut core::ffi::c_char;
        pub fn free(pointer: *mut core::ffi::c_void);
    }
}
#[cfg(target_os = "macos")]
const READ_FLAGS: i32 = 0x1000000; // O_RDONLY | O_CLOEXEC.
#[cfg(target_os = "linux")]
const READ_FLAGS: i32 = 0x80000; // O_RDONLY | O_CLOEXEC.

pub(crate) fn c_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) { return Err(Error::nul_path()); }
    let mut result = bytes.to_vec(); result.push(0); Ok(result)
}
struct Descriptor(i32);
impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: this owner holds the descriptor returned by open and closes
        // it once. Retrying close could affect a subsequently reused number.
        unsafe { native::close(self.0); }
    }
}

pub fn read<P: AsRef<Path>>(path: P) -> Result<Vec<u8>> {
    let name = c_path(path.as_ref())?;
    // SAFETY: name is NUL-terminated; flags select read-only, close-on-exec.
    let raw = unsafe { native::open(name.as_ptr() as *const core::ffi::c_char, READ_FLAGS) };
    if raw < 0 { return Err(Error::last_os_error()); }
    let fd = Descriptor(raw);
    let mut result = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        // SAFETY: fd remains live, and buffer has precisely the supplied writable
        // byte capacity. Only bytes actually returned by read are appended.
        let count = unsafe { native::read(fd.0, buffer.as_mut_ptr() as *mut core::ffi::c_void, buffer.len()) };
        if count == 0 { return Ok(result); }
        if count < 0 {
            let error = Error::last_os_error();
            if error.raw_os_error() == Some(4) { continue; }
            return Err(error);
        }
        result.extend_from_slice(&buffer[..count as usize]);
    }
}
pub fn read_to_string<P: AsRef<Path>>(path: P) -> Result<String> {
    String::from_utf8(read(path)?).map_err(|_| Error::invalid_utf8())
}

pub(crate) fn is_file(path: &Path) -> bool {
    let name = match c_path(path) { Ok(name) => name, Err(_) => return false };
    // Darwin and the supported 64-bit Linux stat records fit in 256 bytes
    // with alignment at most eight. The only interpreted field is st_mode;
    // all other bytes, including padding, remain opaque initialized storage.
    let mut storage = [0u64; 32];
    // SAFETY: name is NUL-terminated and storage is aligned, initialized and
    // larger than the native stat record on each admitted target.
    if unsafe { native::stat(name.as_ptr(), storage.as_mut_ptr() as *mut u8) } != 0 { return false; }
    #[cfg(target_os = "macos")]
    // SAFETY: Darwin st_mode is a u16 at offset four in struct stat.
    let mode = unsafe { *((storage.as_ptr() as *const u8).add(4) as *const u16) } as u32;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    // SAFETY: Linux x86-64 st_mode is a u32 at offset 24.
    let mode = unsafe { *((storage.as_ptr() as *const u8).add(24) as *const u32) };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    // SAFETY: Linux AArch64 st_mode is a u32 at offset 16.
    let mode = unsafe { *((storage.as_ptr() as *const u8).add(16) as *const u32) };
    mode & 0xf000 == 0x8000
}

/// Copies a non-null live C string. The caller guarantees termination and
/// readability through the first NUL; no reference escapes its allocation.
pub(crate) unsafe fn copy_c_string(raw: *const u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut index = 0;
    // SAFETY: the caller guarantees the source through its first NUL.
    unsafe { while *raw.add(index) != 0 { bytes.push(*raw.add(index)); index += 1; } }
    bytes
}
struct Resolved(*mut core::ffi::c_char);
impl Drop for Resolved {
    fn drop(&mut self) {
        // SAFETY: realpath(NULL output) returned this malloc allocation, and
        // the guard owns it until after its bytes have been copied.
        unsafe { native::free(self.0 as *mut core::ffi::c_void); }
    }
}
pub fn canonicalize<P: AsRef<Path>>(path: P) -> Result<PathBuf> {
    let name = c_path(path.as_ref())?;
    // SAFETY: name is NUL-terminated; null output requests libc allocation.
    let raw = unsafe { native::realpath(name.as_ptr() as *const core::ffi::c_char, core::ptr::null_mut()) };
    if raw.is_null() { return Err(Error::last_os_error()); }
    let resolved = Resolved(raw);
    // SAFETY: successful realpath returns a terminated path owned by the guard.
    let bytes = unsafe { copy_c_string(resolved.0 as *const u8) };
    Ok(PathBuf::from(OsString { bytes }))
}


#[cfg(target_os = "macos")]
const APPEND_FLAG: i32 = 0x8;
#[cfg(target_os = "linux")]
const APPEND_FLAG: i32 = 0x400;
#[cfg(target_os = "macos")]
const CREATE_FLAG: i32 = 0x200;
#[cfg(target_os = "linux")]
const CREATE_FLAG: i32 = 0x40;
#[cfg(target_os = "macos")]
const TRUNCATE_FLAG: i32 = 0x400;
#[cfg(target_os = "linux")]
const TRUNCATE_FLAG: i32 = 0x200;
#[cfg(target_os = "macos")]
const EXCLUSIVE_FLAG: i32 = 0x800;
#[cfg(target_os = "linux")]
const EXCLUSIVE_FLAG: i32 = 0x80;
#[cfg(target_os = "macos")]
const DUPLICATE_CLOEXEC: i32 = 67;
#[cfg(target_os = "linux")]
const DUPLICATE_CLOEXEC: i32 = 1030;

#[cfg(target_os = "linux")]
const UTIME_OMIT: i64 = (1 << 30) - 2;

/// The access and modification times to update on a file.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileTimes {
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
    #[cfg(target_os = "macos")]
    created: Option<SystemTime>,
}

impl FileTimes {
    /// Starts with neither timestamp selected.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the new access time.
    pub fn set_accessed(mut self, time: SystemTime) -> Self {
        self.accessed = Some(time);
        self
    }

    /// Sets the new modification time.
    pub fn set_modified(mut self, time: SystemTime) -> Self {
        self.modified = Some(time);
        self
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn with_created(mut self, time: SystemTime) -> Self {
        self.created = Some(time);
        self
    }

    #[cfg(target_os = "linux")]
    fn timestamps(&self) -> [Timespec; 2] {
        fn timestamp(time: Option<SystemTime>) -> Timespec {
            match time {
                Some(time) => time.to_timespec(),
                None => Timespec { secs: 0, nanos: UTIME_OMIT },
            }
        }
        [timestamp(self.accessed), timestamp(self.modified)]
    }
}

/// Updates the selected times, following symbolic links.
pub fn set_times<P: AsRef<Path>>(path: P, times: FileTimes) -> Result<()> {
    set_path_times(path.as_ref(), times, true)
}

/// Updates the selected times on the path itself, including symbolic links.
pub fn set_times_nofollow<P: AsRef<Path>>(path: P, times: FileTimes) -> Result<()> {
    set_path_times(path.as_ref(), times, false)
}

#[cfg(target_os = "linux")]
fn set_path_times(path: &Path, times: FileTimes, follow: bool) -> Result<()> {
    unsafe extern "C" {
        fn utimensat(dir: i32, path: *const u8, times: *const Timespec, flags: i32) -> i32;
    }
    const CURRENT_DIRECTORY: i32 = -100; // AT_FDCWD
    const NOFOLLOW: i32 = 0x100; // AT_SYMLINK_NOFOLLOW
    let path = c_path(path)?;
    let times = times.timestamps();
    let flags = if follow { 0 } else { NOFOLLOW };
    // SAFETY: path is terminated and times contains two native timespecs.
    if unsafe { utimensat(CURRENT_DIRECTORY, path.as_ptr(), times.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
mod darwin_times {
    use super::{Error, FileTimes, Path, Result, Timespec, c_path};

    #[repr(C)]
    struct AttrList {
        bitmap_count: u16,
        reserved: u16,
        common: u32,
        volume: u32,
        directory: u32,
        file: u32,
        fork: u32,
    }
    unsafe extern "C" {
        fn setattrlist(path: *const u8, list: *mut AttrList, times: *mut Timespec,
                       len: usize, flags: u32) -> i32;
        fn fsetattrlist(fd: i32, list: *mut AttrList, times: *mut Timespec,
                        len: usize, flags: u32) -> i32;
    }
    const CREATED: u32 = 0x200; // ATTR_CMN_CRTIME
    const MODIFIED: u32 = 0x400; // ATTR_CMN_MODTIME
    const ACCESSED: u32 = 0x1000; // ATTR_CMN_ACCTIME
    const NOFOLLOW: u32 = 1; // FSOPT_NOFOLLOW

    struct Attributes {
        list: AttrList,
        times: [Timespec; 3],
        size: usize,
    }

    impl Attributes {
        fn new(times: FileTimes) -> Self {
            let mut list = AttrList {
                bitmap_count: 5, reserved: 0, common: 0, volume: 0, directory: 0, file: 0, fork: 0,
            };
            let mut values = [
                Timespec { secs: 0, nanos: 0 },
                Timespec { secs: 0, nanos: 0 },
                Timespec { secs: 0, nanos: 0 },
            ];
            let mut len = 0;
            // Darwin expects selected times packed in ascending attribute order.
            for (bit, time) in [
                (CREATED, times.created), (MODIFIED, times.modified), (ACCESSED, times.accessed),
            ] {
                if let Some(time) = time {
                    list.common |= bit;
                    values[len] = time.to_timespec();
                    len += 1;
                }
            }
            Self { list, times: values, size: len * core::mem::size_of::<Timespec>() }
        }
    }

    pub(super) fn set_path_times(path: &Path, times: FileTimes, follow: bool) -> Result<()> {
        let path = c_path(path)?;
        let mut attributes = Attributes::new(times);
        let flags = if follow { 0 } else { NOFOLLOW };
        // SAFETY: the path is terminated and the buffer matches the bitmap.
        let result = unsafe { setattrlist(
            path.as_ptr(), &mut attributes.list, attributes.times.as_mut_ptr(), attributes.size, flags,
        ) };
        if result == 0 { Ok(()) } else { Err(Error::last_os_error()) }
    }

    pub(super) fn set_file_times(fd: i32, times: FileTimes) -> Result<()> {
        let mut attributes = Attributes::new(times);
        // SAFETY: the file remains live and the buffer matches the bitmap.
        let result = unsafe { fsetattrlist(
            fd, &mut attributes.list, attributes.times.as_mut_ptr(), attributes.size, 0,
        ) };
        if result == 0 { Ok(()) } else { Err(Error::last_os_error()) }
    }
}

#[cfg(target_os = "macos")]
use darwin_times::set_path_times;

/// An owned operating-system file descriptor, closed exactly once on drop.
pub struct File { descriptor: Descriptor }
impl File {
    pub fn options() -> OpenOptions { OpenOptions::new() }
    pub fn open<P: AsRef<Path>>(path: P) -> Result<File> { OpenOptions::new().read(true).open(path) }
    pub fn create<P: AsRef<Path>>(path: P) -> Result<File> { OpenOptions::new().write(true).create(true).truncate(true).open(path) }
    pub fn create_new<P: AsRef<Path>>(path: P) -> Result<File> { OpenOptions::new().read(true).write(true).create_new(true).open(path) }
    pub(crate) fn raw_fd(&self) -> i32 { self.descriptor.0 }
    pub(crate) unsafe fn from_raw_fd_unchecked(fd: i32) -> Self { Self { descriptor: Descriptor(fd) } }
    pub(crate) fn into_raw_fd_unchecked(self) -> i32 { core::mem::ManuallyDrop::new(self).descriptor.0 }
    fn read_buffer(&self, buffer: &mut [u8]) -> Result<usize> {
        // SAFETY: this owner retains a live descriptor; buffer supplies writable
        // storage of exactly the specified length, bounded to ssize_t::MAX.
        let count=unsafe{native::read(self.raw_fd(),buffer.as_mut_ptr() as *mut core::ffi::c_void,buffer.len().min(isize::MAX as usize))};
        if count<0 {Err(Error::last_os_error())}else{Ok(count as usize)}
    }
    fn write_buffer(&self, buffer: &[u8]) -> Result<usize> {
        // SAFETY: the live descriptor and readable buffer are retained for the
        // call. Unbuffered file writes return their actual short-write count.
        let count=unsafe{native::write(self.raw_fd(),buffer.as_ptr() as *const core::ffi::c_void,buffer.len().min(isize::MAX as usize))};
        if count<0 {Err(Error::last_os_error())}else{Ok(count as usize)}
    }
    fn seek_position(&self,position:SeekFrom)->Result<u64>{
        let (offset,whence)=match position{
            SeekFrom::Start(position)=>{
                if position>i64::MAX as u64{return Err(ErrorKind::InvalidInput.into());}
                (position as i64,0)
            }
            SeekFrom::Current(offset)=>(offset,1),SeekFrom::End(offset)=>(offset,2),
        };
        // SAFETY: fd is live; off_t is signed 64-bit on all admitted Unix targets.
        let result=unsafe{native::lseek(self.raw_fd(),offset,whence)};
        if result<0{Err(Error::last_os_error())}else{Ok(result as u64)}
    }
    pub fn set_len(&self,length:u64)->Result<()>{
        // SAFETY: fd remains owned; a length outside off_t's range becomes a
        // negative offset and the kernel rejects it without modifying the file.
        if unsafe{native::ftruncate(self.raw_fd(),length as i64)}<0{Err(Error::last_os_error())}else{Ok(())}
    }
    /// Flushes file contents to the device; on macOS this is sync_all.
    pub fn sync_data(&self)->Result<()>{
        #[cfg(target_os = "linux")]
        {
            unsafe extern "C" { fn fdatasync(fd: i32) -> i32; }
            // SAFETY: fd remains owned for the complete synchronization call.
            if unsafe{fdatasync(self.raw_fd())}<0{return Err(Error::last_os_error());}
            Ok(())
        }
        #[cfg(target_os = "macos")]
        { self.sync_all() }
    }
    pub fn sync_all(&self)->Result<()>{
        // SAFETY: fd remains owned for the complete synchronization call.
        if unsafe{native::fsync(self.raw_fd())}<0{Err(Error::last_os_error())}else{Ok(())}
    }
    pub fn try_clone(&self)->Result<Self>{
        loop{
            // SAFETY: F_DUPFD_CLOEXEC duplicates this live descriptor into a new
            // close-on-exec owner, sharing its open-file description and cursor.
            let fd=unsafe{native::fcntl(self.raw_fd(),DUPLICATE_CLOEXEC,0i32)};
            if fd>=0{return Ok(Self{descriptor:Descriptor(fd)});}
            let error=Error::last_os_error();if error.kind()!=ErrorKind::Interrupted{return Err(error);}
        }
    }
    pub fn metadata(&self)->Result<Metadata>{
        let mut storage=[0u64;32];
        // SAFETY: the aligned buffer exceeds every admitted native stat layout;
        // fstat writes only within that record while this owner keeps fd live.
        if unsafe{native::metadata_fstat(self.raw_fd(),storage.as_mut_ptr() as *mut u8)}<0{return Err(Error::last_os_error());}
        Ok(metadata_record(&storage))
    }
    pub fn set_permissions(&self,permissions:Permissions)->Result<()>{
        // SAFETY: fd is live; native mode_t receives its exact platform width.
        if unsafe{native::fchmod(self.raw_fd(),permissions.mode as native::Mode)}<0{Err(Error::last_os_error())}else{Ok(())}
    }

    /// Updates the selected timestamps without changing the other timestamp.
    pub fn set_times(&self, times: FileTimes) -> Result<()> {
        #[cfg(target_os = "macos")]
        return darwin_times::set_file_times(self.raw_fd(), times);
        #[cfg(target_os = "linux")]
        {
            let timestamps = times.timestamps();
            // SAFETY: the descriptor remains live and futimens reads exactly
            // two native timespec values, with access time first.
            if unsafe { native::futimens(self.raw_fd(), timestamps.as_ptr()) } < 0 {
                Err(Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }

    /// Updates the file's modification time.
    pub fn set_modified(&self, time: SystemTime) -> Result<()> {
        self.set_times(FileTimes::new().set_modified(time))
    }
}
// flock operations, identical on Darwin and Linux.
const LOCK_SHARED: i32 = 1;
const LOCK_EXCLUSIVE: i32 = 2;
const LOCK_NONBLOCKING: i32 = 4;
const LOCK_RELEASE: i32 = 8;
#[cfg(target_os = "macos")]
const WOULD_BLOCK: i32 = 35;
#[cfg(target_os = "linux")]
const WOULD_BLOCK: i32 = 11;

/// Advisory whole-file locks through `flock`, held by the open file
/// description: duplicated handles share them, and closing it releases them.
impl File {
    pub fn lock(&self) -> Result<()> { self.flock(LOCK_EXCLUSIVE) }
    pub fn lock_shared(&self) -> Result<()> { self.flock(LOCK_SHARED) }
    pub fn try_lock(&self) -> core::result::Result<(), TryLockError> { self.try_flock(LOCK_EXCLUSIVE) }
    pub fn try_lock_shared(&self) -> core::result::Result<(), TryLockError> { self.try_flock(LOCK_SHARED) }
    pub fn unlock(&self) -> Result<()> { self.flock(LOCK_RELEASE) }
    fn flock(&self, operation: i32) -> Result<()> {
        // SAFETY: this owner keeps the descriptor live for the call; flock takes
        // no pointers.
        if unsafe { native::flock(self.raw_fd(), operation) } < 0 { Err(Error::last_os_error()) } else { Ok(()) }
    }
    fn try_flock(&self, operation: i32) -> core::result::Result<(), TryLockError> {
        match self.flock(operation | LOCK_NONBLOCKING) {
            Ok(()) => Ok(()),
            Err(error) if error.raw_os_error() == Some(WOULD_BLOCK) => Err(TryLockError::WouldBlock),
            Err(error) => Err(TryLockError::Error(error)),
        }
    }
}

/// Why [`File::try_lock`] or [`File::try_lock_shared`] did not take the lock.
pub enum TryLockError {
    /// The lock could not be acquired because of an I/O error.
    Error(Error),
    /// Another handle holds a conflicting lock.
    WouldBlock,
}
impl core::fmt::Debug for TryLockError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            TryLockError::Error(error) => core::fmt::Debug::fmt(error, f),
            TryLockError::WouldBlock => core::fmt::Debug::fmt("WouldBlock", f),
        }
    }
}
impl core::fmt::Display for TryLockError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            TryLockError::Error(_) => "lock acquisition failed due to I/O error",
            TryLockError::WouldBlock => "lock acquisition failed because the operation would block",
        })
    }
}
impl core::error::Error for TryLockError {}
impl From<TryLockError> for Error {
    fn from(error: TryLockError) -> Error {
        match error {
            TryLockError::Error(error) => error,
            TryLockError::WouldBlock => ErrorKind::WouldBlock.into(),
        }
    }
}

impl core::fmt::Debug for File{
    fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result{f.debug_struct("File").field("fd",&self.raw_fd()).finish()}
}
impl Read for File{fn read(&mut self,buffer:&mut[u8])->Result<usize>{self.read_buffer(buffer)}}
impl Read for &File{fn read(&mut self,buffer:&mut[u8])->Result<usize>{self.read_buffer(buffer)}}
impl Write for File{
    fn write(&mut self,buffer:&[u8])->Result<usize>{self.write_buffer(buffer)}
    // File has no userspace buffering; durability is provided by sync_all.
    fn flush(&mut self)->Result<()>{Ok(())}
}
impl Write for &File{
    fn write(&mut self,buffer:&[u8])->Result<usize>{self.write_buffer(buffer)}
    fn flush(&mut self)->Result<()>{Ok(())}
}
impl Seek for File{fn seek(&mut self,position:SeekFrom)->Result<u64>{self.seek_position(position)}}
impl Seek for &File{fn seek(&mut self,position:SeekFrom)->Result<u64>{self.seek_position(position)}}
impl Read for Arc<File>{fn read(&mut self,buffer:&mut[u8])->Result<usize>{self.read_buffer(buffer)}}
impl Write for Arc<File>{
    fn write(&mut self,buffer:&[u8])->Result<usize>{self.write_buffer(buffer)}
    fn flush(&mut self)->Result<()>{Ok(())}
}
impl Seek for Arc<File>{fn seek(&mut self,position:SeekFrom)->Result<u64>{self.seek_position(position)}}

/// Options applied atomically when opening a file.
#[derive(Clone,Debug)]
pub struct OpenOptions { read:bool, write:bool, append:bool, truncate:bool, create:bool, create_new:bool, pub(crate) custom_flags:i32, pub(crate) mode:u32 }
impl OpenOptions{
    pub fn new()->Self{Self{read:false,write:false,append:false,truncate:false,create:false,create_new:false,custom_flags:0,mode:0o666}}
    pub fn read(&mut self,enabled:bool)->&mut Self{self.read=enabled;self}
    pub fn write(&mut self,enabled:bool)->&mut Self{self.write=enabled;self}
    pub fn append(&mut self,enabled:bool)->&mut Self{self.append=enabled;self}
    pub fn truncate(&mut self,enabled:bool)->&mut Self{self.truncate=enabled;self}
    pub fn create(&mut self,enabled:bool)->&mut Self{self.create=enabled;self}
    pub fn create_new(&mut self,enabled:bool)->&mut Self{self.create_new=enabled;self}
    pub fn open<P:AsRef<Path>>(&self,path:P)->Result<File>{
        if !(self.read||self.write||self.append)
            || (!(self.write||self.append)&&(self.create||self.create_new||self.truncate))
            || (self.append&&self.truncate&&!self.create_new){return Err(ErrorKind::InvalidInput.into());}
        let mut flags=READ_FLAGS|(self.custom_flags&!3);
        flags|=if self.read&&(self.write||self.append){2}else if self.write||self.append{1}else{0};
        if self.append{flags|=APPEND_FLAG;}
        if self.create_new{flags|=CREATE_FLAG|EXCLUSIVE_FLAG;}else{
            if self.create{flags|=CREATE_FLAG;}
            if self.truncate{flags|=TRUNCATE_FLAG;}
        }
        let name=c_path(path.as_ref())?;
        loop{
            // SAFETY: path is NUL-terminated, flags select a checked access
            // mode, and variadic mode uses C's promoted unsigned-int width.
            let fd=unsafe{native::open(name.as_ptr() as *const core::ffi::c_char,flags,self.mode)};
            if fd>=0{return Ok(File{descriptor:Descriptor(fd)});}
            let error=Error::last_os_error();if error.kind()!=ErrorKind::Interrupted{return Err(error);}
        }
    }
}
impl Default for OpenOptions{fn default()->Self{Self::new()}}

#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Permissions { pub(crate) mode:u32 }
impl Permissions{
    pub fn readonly(&self)->bool{self.mode&0o222==0}
    pub fn set_readonly(&mut self,readonly:bool){if readonly{self.mode&=!0o222;}else{self.mode|=0o222;}}
}
#[derive(Clone,Debug)]
pub struct Metadata{mode:u32,len:u64,pub(crate) native:[u64;32]}
impl Metadata{
    pub fn len(&self)->u64{self.len}
    pub fn is_file(&self)->bool{self.mode&0xf000==0x8000}
    pub fn is_dir(&self)->bool{self.mode&0xf000==0x4000}
    pub fn permissions(&self)->Permissions{Permissions{mode:self.mode}}
    pub fn file_type(&self)->FileType{FileType{mode:self.mode}}
    pub fn is_symlink(&self)->bool{self.mode&0xf000==0xa000}
    /// The last modification time.
    pub fn modified(&self)->Result<crate::time::SystemTime>{
        use crate::os::unix::fs::MetadataExt;
        Ok(system_time(self.mtime(),self.mtime_nsec()))
    }
    /// The last access time.
    pub fn accessed(&self)->Result<crate::time::SystemTime>{
        #[cfg(target_os="macos")]
        { Ok(system_time(self.native[4] as i64,self.native[5] as i64)) }
        #[cfg(target_os="linux")]
        { Ok(system_time(self.native[9] as i64,self.native[10] as i64)) }
    }
    /// The creation time, which macOS records and Linux's stat does not.
    pub fn created(&self)->Result<crate::time::SystemTime>{
        #[cfg(target_os="macos")]
        { Ok(system_time(self.native[10] as i64,self.native[11] as i64)) }
        #[cfg(target_os="linux")]
        { Err(Error::new(ErrorKind::Unsupported,"creation time is not available on this platform currently")) }
    }
}
fn system_time(secs:i64,nanos:i64)->crate::time::SystemTime{
    let since=crate::time::Duration::new(secs.unsigned_abs(),nanos as u32);
    if secs>=0{crate::time::UNIX_EPOCH+since}else{crate::time::UNIX_EPOCH-crate::time::Duration::from_secs(secs.unsigned_abs())+crate::time::Duration::new(0,nanos as u32)}
}
fn metadata_record(storage:&[u64;32])->Metadata{
    let pointer=storage.as_ptr() as *const u8;
    #[cfg(target_os="macos")]
    // SAFETY: Darwin inode64 stat's st_mode is u16 at4 and st_size i64 at96.
    let (mode,len)=unsafe{(*(pointer.add(4) as *const u16) as u32,*(pointer.add(96) as *const i64) as u64)};
    #[cfg(all(target_os="linux",target_arch="x86_64"))]
    // SAFETY: native Linux x86-64 stat stores mode at24 and size at48.
    let (mode,len)=unsafe{(*(pointer.add(24) as *const u32),*(pointer.add(48) as *const i64) as u64)};
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    // SAFETY: native Linux AArch64 stat stores mode at16 and size at48.
    let (mode,len)=unsafe{(*(pointer.add(16) as *const u32),*(pointer.add(48) as *const i64) as u64)};
    Metadata{mode,len,native:*storage}
}
pub fn metadata<P:AsRef<Path>>(path:P)->Result<Metadata>{
    let name=c_path(path.as_ref())?;let mut storage=[0u64;32];
    // SAFETY: path is NUL-terminated; aligned storage exceeds the native record.
    if unsafe{native::metadata_stat(name.as_ptr() as *const core::ffi::c_char,storage.as_mut_ptr() as *mut u8)}<0{return Err(Error::last_os_error());}
    Ok(metadata_record(&storage))
}
pub fn set_permissions<P:AsRef<Path>>(path:P,permissions:Permissions)->Result<()>{
    let name=c_path(path.as_ref())?;
    // SAFETY: path is NUL-terminated and mode has native mode_t width.
    if unsafe{native::chmod(name.as_ptr() as *const core::ffi::c_char,permissions.mode as native::Mode)}<0{Err(Error::last_os_error())}else{Ok(())}
}

pub(crate) fn change_owner(path: &Path, uid: Option<u32>, gid: Option<u32>, follow_links: bool) -> Result<()> {
    let name = c_path(path)?;
    let name = name.as_ptr() as *const core::ffi::c_char;
    let uid = uid.unwrap_or(u32::MAX);
    let gid = gid.unwrap_or(u32::MAX);
    // SAFETY: the path is NUL-terminated and stays live through either call.
    let result = unsafe {
        if follow_links { native::chown(name, uid, gid) } else { native::lchown(name, uid, gid) }
    };
    if result < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

pub(crate) fn chroot(path: &Path) -> Result<()> {
    let name = c_path(path)?;
    // SAFETY: the path is NUL-terminated and stays live through the call.
    let result = unsafe { native::chroot(name.as_ptr() as *const core::ffi::c_char) };
    if result < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

pub fn write<P:AsRef<Path>,C:AsRef<[u8]>>(path:P,contents:C)->Result<()>{File::create(path)?.write_all(contents.as_ref())}
/// Options for creating directories, including parents and Unix permissions.
#[derive(Debug)]
pub struct DirBuilder { recursive: bool, pub(crate) mode: u32 }
impl DirBuilder {
    /// Creates non-recursive options with Unix mode 0o777, filtered by umask.
    pub fn new() -> Self { Self { recursive: false, mode: 0o777 } }
    pub fn recursive(&mut self, recursive: bool) -> &mut Self { self.recursive = recursive; self }
    pub fn create<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        let path = path.as_ref();
        if !self.recursive { return self.mkdir(path); }
        if path.as_os_str().is_empty() || path.parent().is_none() { return Ok(()); }
        let mut missing = Vec::new();
        let mut current = path;
        loop {
            match self.mkdir(current) {
                Ok(()) => break,
                Err(error) if error.kind() == ErrorKind::AlreadyExists && current.is_dir() => break,
                Err(error) if error.kind() == ErrorKind::NotFound => missing.push(current),
                Err(error) => return Err(error),
            }
            match current.parent() {
                Some(parent) if !parent.as_os_str().is_empty() && parent.parent().is_some() => current = parent,
                _ => break,
            }
        }
        for path in missing.into_iter().rev() {
            if let Err(error) = self.mkdir(path) {
                if error.kind() != ErrorKind::AlreadyExists || !path.is_dir() { return Err(error); }
            }
        }
        Ok(())
    }
    fn mkdir(&self, path: &Path) -> Result<()> {
        let name = c_path(path)?;
        // SAFETY: path is NUL-terminated; mode is converted to native mode_t.
        if unsafe { native::mkdir(name.as_ptr() as *const core::ffi::c_char, self.mode as native::Mode) } < 0 {
            Err(Error::last_os_error())
        } else { Ok(()) }
    }
}
pub fn create_dir<P: AsRef<Path>>(path: P) -> Result<()> { DirBuilder::new().create(path) }
pub fn create_dir_all<P: AsRef<Path>>(path: P) -> Result<()> { DirBuilder::new().recursive(true).create(path) }
pub fn rename<P:AsRef<Path>,Q:AsRef<Path>>(from:P,to:Q)->Result<()>{
    let from=c_path(from.as_ref())?;let to=c_path(to.as_ref())?;
    // SAFETY: both byte paths are retained NUL-terminated buffers. POSIX rename
    // performs replacement atomically without exposing an incomplete new file.
    if unsafe{native::rename(from.as_ptr() as *const core::ffi::c_char,to.as_ptr() as *const core::ffi::c_char)}<0{Err(Error::last_os_error())}else{Ok(())}
}
pub fn remove_file<P:AsRef<Path>>(path:P)->Result<()>{
    let name=c_path(path.as_ref())?;
    // SAFETY: the NUL-terminated path remains live; unlink never follows a
    // final symlink and does not remove an existing open file description.
    if unsafe{native::unlink(name.as_ptr() as *const core::ffi::c_char)}<0{Err(Error::last_os_error())}else{Ok(())}
}

/// Removes an empty directory.
pub fn remove_dir<P: AsRef<Path>>(path: P) -> Result<()> {
    let name = c_path(path.as_ref())?;
    // SAFETY: the NUL-terminated path remains live throughout the call.
    if unsafe { native::rmdir(name.as_ptr() as *const core::ffi::c_char) } < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The kind of a directory entry, without following symbolic links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileType { pub(crate) mode: u32 }
impl FileType {
    pub fn is_file(&self) -> bool { self.mode & 0xf000 == 0x8000 }
    pub fn is_dir(&self) -> bool { self.mode & 0xf000 == 0x4000 }
    pub fn is_symlink(&self) -> bool { self.mode & 0xf000 == 0xa000 }
}

/// Reads metadata for the link itself rather than its destination.
pub fn symlink_metadata<P: AsRef<Path>>(path: P) -> Result<Metadata> {
    unsafe extern "C" {
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        #[link_name = "lstat$INODE64"]
        fn link_stat(path: *const u8, storage: *mut u64) -> i32;
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        #[link_name = "lstat"]
        fn link_stat(path: *const u8, storage: *mut u64) -> i32;
    }
    let path = c_path(path.as_ref())?;
    let mut storage = [0u64; 32];
    // SAFETY: aligned storage exceeds the supported native stat records;
    // path is terminated and remains live throughout the call.
    if unsafe { link_stat(path.as_ptr(), storage.as_mut_ptr()) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(metadata_record(&storage))
}

/// An owned directory entry; it remains usable after its iterator is dropped.
#[derive(Debug)]
pub struct DirEntry { path: PathBuf, name: OsString, pub(crate) ino: u64 }
impl DirEntry {
    pub fn path(&self) -> PathBuf { self.path.clone() }
    pub fn file_name(&self) -> OsString { self.name.clone() }
    pub fn metadata(&self) -> Result<Metadata> { symlink_metadata(&self.path) }
    pub fn file_type(&self) -> Result<FileType> { Ok(self.metadata()?.file_type()) }
}

unsafe extern "C" {
    fn opendir(path: *const u8) -> *mut core::ffi::c_void;
    fn closedir(directory: *mut core::ffi::c_void) -> i32;
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[link_name = "readdir$INODE64"]
    fn directory_entry(directory: *mut core::ffi::c_void) -> *const u8;
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[link_name = "readdir"]
    fn directory_entry(directory: *mut core::ffi::c_void) -> *const u8;
    #[cfg(target_os = "macos")]
    fn __error() -> *mut i32;
    #[cfg(target_os = "linux")]
    fn __errno_location() -> *mut i32;
}

/// A directory stream. Entries copy native names before advancing the stream.
pub struct ReadDir { directory: *mut core::ffi::c_void, path: PathBuf, done: bool }
// SAFETY: the iterator exclusively owns the stream, which may be transferred
// to another thread. Each call uses that thread's errno.
unsafe impl Send for ReadDir {}
// SAFETY: shared access only reads the owned path. Advancing and closing the
// stream require exclusive access.
unsafe impl Sync for ReadDir {}
impl Drop for ReadDir {
    fn drop(&mut self) {
        // SAFETY: this iterator owns the successful opendir result exclusively.
        unsafe { closedir(self.directory); }
    }
}
impl core::fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReadDir").field("path", &self.path).finish()
    }
}
impl Iterator for ReadDir {
    type Item = Result<DirEntry>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done { return None; }
        loop {
            // SAFETY: libc provides the current thread's writable errno slot.
            // readdir needs errno cleared to distinguish end-of-stream from error.
            unsafe {
                #[cfg(target_os = "macos")]
                { *__error() = 0; }
                #[cfg(target_os = "linux")]
                { *__errno_location() = 0; }
            }
            // SAFETY: this iterator owns a live directory stream; the entry
            // remains readable until the next call on this stream or its drop.
            let entry = unsafe { directory_entry(self.directory) };
            if entry.is_null() {
                let error = Error::last_os_error();
                self.done = true;
                return if error.raw_os_error() == Some(0) { None } else { Some(Err(error)) };
            }
            // Darwin inode64 and Linux dirent64 both store reclen at byte 16.
            // Their names start at byte 21 and 19 respectively. Read only the
            // returned record and copy the name before calling readdir again.
            #[cfg(target_os = "macos")]
            let start = 21usize;
            #[cfg(target_os = "linux")]
            let start = 19usize;
            // SAFETY: the native directory record has its fixed header and
            // d_reclen bytes of readable storage, including the terminated name.
            let name = unsafe {
                let length = *(entry.add(16) as *const u16) as usize;
                let bytes = core::slice::from_raw_parts(entry.add(start), length - start);
                let end = bytes.iter().position(|&b| b == 0).unwrap();
                OsString { bytes: bytes[..end].to_vec() }
            };
            if name.as_os_str() == crate::ffi::OsStr::new(".") || name.as_os_str() == crate::ffi::OsStr::new("..") { continue; }
            // SAFETY: both records start with the 64-bit inode number.
            let ino = unsafe { *(entry as *const u64) };
            return Some(Ok(DirEntry { path: self.path.join(&name), name, ino }));
        }
    }
}

/// Opens a directory for iteration, retaining non-Unicode entry names.
pub fn read_dir<P: AsRef<Path>>(path: P) -> Result<ReadDir> {
    let path = path.as_ref();
    let name = c_path(path)?;
    // SAFETY: name is terminated and remains live for the synchronous open.
    let directory = unsafe { opendir(name.as_ptr()) };
    if directory.is_null() { return Err(Error::last_os_error()); }
    Ok(ReadDir { directory, path: path.to_path_buf(), done: false })
}

/// Creates a symbolic link; the destination need not exist.
pub(crate) fn symlink(original: &Path, link: &Path) -> Result<()> {
    unsafe extern "C" { fn symlink(original: *const u8, link: *const u8) -> i32; }
    let original = c_path(original)?;
    let link = c_path(link)?;
    // SAFETY: both byte paths are terminated and retained throughout the call.
    if unsafe { symlink(original.as_ptr(), link.as_ptr()) } < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

/// Removes a directory tree without traversing symbolic links.
#[cfg(target_os = "macos")]
pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> Result<()> {
    let path = path.as_ref();
    let kind = symlink_metadata(path)?.file_type();
    if kind.is_symlink() { return remove_file(path); }
    if !kind.is_dir() { return Err(Error::from_raw_os_error(20)); }
    unsafe extern "C" { fn removefile(path: *const u8, state: *mut core::ffi::c_void, flags: u32) -> i32; }
    let name = c_path(path)?;
    // SAFETY: name is terminated. Darwin's recursive removal uses physical
    // traversal; no callback/state is supplied and symbolic links are not followed.
    if unsafe { removefile(name.as_ptr(), core::ptr::null_mut(), 1) } < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

/// Removes a directory tree without traversing symbolic links.
#[cfg(target_os = "linux")]
pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> Result<()> {
    // A trailing slash must not turn a root symlink into an ancestor that
    // open(O_NOFOLLOW) would follow before reaching its final component.
    let bytes = path.as_ref().as_os_str().as_encoded_bytes();
    let mut length = bytes.len();
    while length > 1 && bytes[length - 1] == b'/' { length -= 1; }
    let path = PathBuf::from(OsString { bytes: bytes[..length].to_vec() });
    let raw = path.as_os_str().as_encoded_bytes();
    let (parent, entry) = match raw.iter().rposition(|&byte| byte == b'/') {
        Some(index) if index + 1 < raw.len() => (&raw[..index.max(1)], &raw[index + 1..]),
        _ => (b".".as_slice(), raw),
    };
    let parent = c_path(Path::new(&OsString { bytes: parent.to_vec() }))?;
    let name = c_path(Path::new(&OsString { bytes: entry.to_vec() }))?;
    // SAFETY: O_PATH pins the parent without requiring read permission. Its
    // path may contain symlinks, just as ordinary Unix pathname resolution does.
    let parent = unsafe { directory_native::openat(-100, parent.as_ptr(), directory_native::PARENT_FLAGS) };
    if parent < 0 { return Err(Error::last_os_error()); }
    let parent = Descriptor(parent);
    let mut storage = [0u64; 32];
    // SAFETY: the name is terminated and the aligned buffer exceeds the native
    // stat record. AT_SYMLINK_NOFOLLOW classifies the entry in this pinned parent.
    if unsafe { directory_native::fstatat(parent.0, name.as_ptr(), storage.as_mut_ptr(), 0x100) } < 0 {
        return Err(Error::last_os_error());
    }
    let kind = metadata_record(&storage).file_type();
    if kind.is_symlink() {
        if length != bytes.len() { return Err(Error::from_raw_os_error(20)); }
        // SAFETY: unlinkat removes the named entry without following a symlink.
        return if unsafe { directory_native::unlinkat(parent.0, name.as_ptr(), 0) } < 0 {
            Err(Error::last_os_error())
        } else { Ok(()) };
    }
    if !kind.is_dir() { return Err(Error::from_raw_os_error(20)); }
    // SAFETY: both the initial open and final unlink use the same parent fd.
    // O_NOFOLLOW rejects replacement of the selected directory with a symlink.
    let fd = unsafe { directory_native::openat(parent.0, name.as_ptr(), directory_native::OPEN_FLAGS) };
    if fd < 0 { return Err(Error::last_os_error()); }
    remove_directory_contents(Descriptor(fd))?;
    // SAFETY: unlinkat removes only the named directory entry, never a symlink target.
    if unsafe { directory_native::unlinkat(parent.0, name.as_ptr(), 0x200) } < 0 {
        Err(Error::last_os_error())
    } else { Ok(()) }
}

#[cfg(target_os = "linux")]
mod directory_native {
    // O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC.
    #[cfg(target_arch = "x86_64")]
    pub const OPEN_FLAGS: i32 = 0xb0000;
    #[cfg(target_arch = "aarch64")]
    pub const OPEN_FLAGS: i32 = 0x8c000;
    // O_PATH | O_DIRECTORY | O_CLOEXEC. Parent paths may follow symlinks.
    #[cfg(target_arch = "x86_64")]
    pub const PARENT_FLAGS: i32 = 0x290000;
    #[cfg(target_arch = "aarch64")]
    pub const PARENT_FLAGS: i32 = 0x284000;
    unsafe extern "C" {
        pub fn fstatat(directory: i32, name: *const u8, storage: *mut u64, flags: i32) -> i32;
        pub fn openat(directory: i32, name: *const u8, flags: i32, ...) -> i32;
        pub fn fdopendir(fd: i32) -> *mut core::ffi::c_void;
        pub fn unlinkat(directory: i32, name: *const u8, flags: i32) -> i32;
    }
}

#[cfg(target_os = "linux")]
fn remove_directory_contents(fd: Descriptor) -> Result<()> {
    let raw = fd.0;
    // SAFETY: fd owns an open directory. fdopendir takes ownership on success.
    let stream = unsafe { directory_native::fdopendir(raw) };
    if stream.is_null() { return Err(Error::last_os_error()); }
    core::mem::forget(fd);
    let mut entries = ReadDir { directory: stream, path: PathBuf::new(), done: false };
    for entry in &mut entries {
        let name = c_path(Path::new(&entry?.file_name()))?;
        // SAFETY: the parent fd remains open for this entire iteration. Opening
        // the child relative to it cannot traverse a replaced parent path.
        let child = unsafe { directory_native::openat(raw, name.as_ptr(), directory_native::OPEN_FLAGS) };
        let flags = if child >= 0 {
            remove_directory_contents(Descriptor(child))?;
            0x200 // AT_REMOVEDIR.
        } else {
            let error = Error::last_os_error();
            match error.raw_os_error() {
                Some(2) => continue, // A concurrent remover already deleted it.
                Some(20) | Some(40) => 0, // ENOTDIR or ELOOP: remove the entry itself.
                _ => return Err(error),
            }
        };
        // SAFETY: the copied name is terminated; the parent fd pins this directory.
        if unsafe { directory_native::unlinkat(raw, name.as_ptr(), flags) } < 0 {
            let error = Error::last_os_error();
            if error.raw_os_error() != Some(2) { return Err(error); }
        }
    }
    Ok(())
}

/// Creates a hard link `link` naming the same file as `original`.
pub fn hard_link<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> Result<()> {
    unsafe extern "C" { fn linkat(from_dir: i32, from: *const u8, to_dir: i32, to: *const u8, flags: i32) -> i32; }
    #[cfg(target_os = "macos")]
    const CURRENT_DIRECTORY: i32 = -2;
    #[cfg(target_os = "linux")]
    const CURRENT_DIRECTORY: i32 = -100;
    let original = c_path(original.as_ref())?;
    let link = c_path(link.as_ref())?;
    // SAFETY: both byte paths are terminated and retained throughout the call.
    if unsafe { linkat(CURRENT_DIRECTORY, original.as_ptr(), CURRENT_DIRECTORY, link.as_ptr(), 0) } < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

/// Reads the target of a symbolic link without following it.
pub fn read_link<P: AsRef<Path>>(path: P) -> Result<PathBuf> {
    unsafe extern "C" { fn readlink(path: *const u8, buffer: *mut u8, size: usize) -> isize; }
    let path = c_path(path.as_ref())?;
    let mut buffer: Vec<u8> = Vec::with_capacity(256);
    loop {
        // SAFETY: path is terminated; buffer has the writable capacity passed.
        let count = unsafe { readlink(path.as_ptr(), buffer.as_mut_ptr(), buffer.capacity()) };
        if count < 0 { return Err(Error::last_os_error()); }
        let count = count as usize;
        if count < buffer.capacity() {
            // SAFETY: readlink initialized the first count bytes.
            unsafe { buffer.set_len(count); }
            return Ok(PathBuf::from(OsString { bytes: buffer }));
        }
        buffer.reserve(buffer.capacity());
    }
}

/// Whether the path exists, following symbolic links; other errors are returned.
pub fn exists<P: AsRef<Path>>(path: P) -> Result<bool> { path.as_ref().try_exists() }

/// Copies a regular file's contents and permissions to `to`, returning the
/// number of bytes copied.
pub fn copy<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> Result<u64> {
    let mut reader = File::open(from.as_ref())?;
    let metadata = reader.metadata()?;
    if !metadata.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "the source path is neither a regular file nor a symlink to a regular file"));
    }
    let permissions = metadata.permissions();
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    options.mode = permissions.mode;
    let mut writer = options.open(to.as_ref())?;
    writer.set_permissions(permissions)?;
    crate::io::copy(&mut reader, &mut writer)
}

/// Deprecated name for std::os::unix::fs::symlink.
#[deprecated(note = "replaced with std::os::unix::fs::symlink")]
pub fn soft_link<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> Result<()> { symlink(original.as_ref(), link.as_ref()) }
