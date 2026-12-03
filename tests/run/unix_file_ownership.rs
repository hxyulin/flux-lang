use std::fs;
use std::os::unix::fs::{MetadataExt, chown, chroot, lchown, symlink};

fn main() {
    let root = std::env::temp_dir().join(format!("flux-file-ownership-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let target = root.join("target");
    let missing = root.join("missing");
    let link = root.join("link");
    fs::write(&target, b"").unwrap();
    symlink(&missing, &link).unwrap();

    let target_uid = fs::metadata(&target).unwrap().uid();
    println!("{}", chown(&target, Some(target_uid), None).is_ok());
    println!("{:?}", chown(&link, None, None).unwrap_err().kind());
    println!("{}", lchown(&link, None, None).is_ok());
    println!("{:?}", chroot(&missing).unwrap_err().kind());

    fs::remove_dir_all(root).unwrap();
}
