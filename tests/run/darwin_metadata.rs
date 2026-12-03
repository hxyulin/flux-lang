#![allow(deprecated)]

#[cfg(target_os = "macos")]
fn main() {
    use std::os::darwin::fs::MetadataExt;
    use std::os::macos::raw::stat;
    use std::os::unix::fs::MetadataExt as UnixMetadataExt;

    let metadata = std::fs::metadata(".").unwrap();
    let raw: &stat = metadata.as_raw_stat();
    assert_eq!(metadata.st_dev(), raw.st_dev as u64);
    assert_eq!(metadata.st_mode(), raw.st_mode as u32);
    assert_eq!(metadata.st_nlink(), raw.st_nlink as u64);
    let inode: std::os::unix::raw::ino_t = raw.st_ino;
    assert_eq!(inode, metadata.ino());
    assert_eq!(metadata.st_uid(), raw.st_uid);
    assert_eq!(metadata.st_gid(), raw.st_gid);
    assert_eq!(metadata.st_rdev(), raw.st_rdev as u64);
    assert_eq!(metadata.st_atime(), raw.st_atime);
    assert_eq!(metadata.st_atime_nsec(), raw.st_atime_nsec);
    assert_eq!(metadata.st_mtime(), metadata.mtime());
    assert_eq!(metadata.st_mtime_nsec(), raw.st_mtime_nsec);
    assert_eq!(metadata.st_ctime(), metadata.ctime());
    assert_eq!(metadata.st_ctime_nsec(), raw.st_ctime_nsec);
    assert_eq!(metadata.st_birthtime(), raw.st_birthtime);
    assert_eq!(metadata.st_birthtime_nsec(), raw.st_birthtime_nsec);
    assert_eq!(metadata.st_size(), raw.st_size as u64);
    assert_eq!(metadata.st_blocks(), raw.st_blocks as u64);
    assert_eq!(metadata.st_blksize(), raw.st_blksize as u64);
    assert_eq!(metadata.st_flags(), raw.st_flags);
    assert_eq!(metadata.st_gen(), raw.st_gen);
    assert_eq!(metadata.st_lspare(), raw.st_lspare as u32);
    assert_eq!(
        metadata.st_qspare(),
        [raw.st_qspare[0] as u64, raw.st_qspare[1] as u64]
    );
    let alias_inode = std::os::macos::fs::MetadataExt::st_ino(&metadata);
    assert_eq!(metadata.st_ino(), alias_inode);
    println!(
        "Darwin stat size {} align {}",
        std::mem::size_of::<stat>(),
        std::mem::align_of::<stat>()
    );
}

#[cfg(not(target_os = "macos"))]
fn main() {}
