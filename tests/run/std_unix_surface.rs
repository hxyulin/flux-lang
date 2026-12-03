use std::env;
use std::ffi::c_str::{CStr, CString};
use std::ffi::os_str::{Display, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

fn main() {
    let borrowed: &CStr = c"sample";
    let owned = CString::new("sample").unwrap();
    assert_eq!(owned.as_c_str(), borrowed);

    let mut os = OsString::from("abc");
    assert!(os.try_reserve(usize::MAX).is_err());
    assert!(os.try_reserve_exact(usize::MAX).is_err());
    os.try_reserve_exact(256).unwrap();
    os.shrink_to(3);
    let leaked = os.leak();
    leaked.make_ascii_uppercase();
    let displayed: Display<'_> = leaked.display();
    assert_eq!(displayed.to_string(), "ABC");
    println!("{leaked:?}");

    assert!(Path::new("").is_empty());
    assert!(!Path::new(".").is_empty());
    assert_eq!(Path::new("/a/./b//c/").trim_prefix("/a/b").as_os_str(), "c");
    assert_eq!(Path::new("/a/./b").trim_prefix("x").as_os_str(), "/a/./b");
    assert_eq!(PathBuf::from("abc").into_string().unwrap(), "abc");
    let invalid = PathBuf::from(OsString::from_vec(vec![0xff]));
    assert_eq!(
        invalid
            .into_string()
            .unwrap_err()
            .into_os_string()
            .into_vec(),
        [0xff]
    );

    let original = env::current_dir().unwrap();
    let dir = env::temp_dir().join(format!("flux-set-current-dir-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let expected = dir.canonicalize().unwrap();
    env::set_current_dir(&dir).unwrap();
    assert_eq!(env::current_dir().unwrap(), expected);
    assert_eq!(
        env::set_current_dir("missing").unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        env::set_current_dir("nul\0path").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    env::set_current_dir(original).unwrap();
    fs::remove_dir(dir).unwrap();
    println!("path checks passed");
}
