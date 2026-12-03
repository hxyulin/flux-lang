#![allow(deprecated)]

#[cfg(any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    use std::io::{Error, ErrorKind};
    use std::os::unix::process::{CommandExt, parent_id};
    use std::process::{Command, id};

    unsafe extern "C" {
        fn getuid() -> u32;
        fn getgid() -> u32;
        fn getpgrp() -> i32;
        fn getppid() -> i32;
    }

    // SAFETY: these queries take no arguments and read the process's own IDs.
    let (uid, gid, group, parent) = unsafe { (getuid(), getgid(), getpgrp(), getppid()) };
    let mode = std::env::args().nth(1);
    match mode.as_deref() {
        Some("report") => {
            assert_eq!(parent_id(), parent as u32);
            assert_eq!(group as u32, id());
            assert_eq!(std::env::var("FLUX_TEST_UID").unwrap().parse::<u32>(), Ok(uid));
            assert_eq!(std::env::var("FLUX_TEST_GID").unwrap().parse::<u32>(), Ok(gid));
            println!("child IDs and process group matched");
            return;
        }
        Some("replace") => {
            assert_eq!(Command::new("").exec().kind(), ErrorKind::NotFound);
            let error = Command::new("/bin/sh")
                .env("FLUX_TEST_EXEC", "replacement ran")
                .args(["-c", "printf '%s\\n' \"$FLUX_TEST_EXEC\""])
                .exec();
            panic!("{error}");
        }
        _ => {}
    }

    let executable = std::env::current_exe().unwrap();
    let mut command = Command::new(&executable);
    command
        .arg("report")
        .uid(uid)
        .gid(gid)
        .process_group(0)
        .env("FLUX_TEST_UID", uid.to_string())
        .env("FLUX_TEST_GID", gid.to_string());
    // SAFETY: this callback only returns a value.
    unsafe { command.before_exec(|| Ok(())) };
    let reported = command.output().unwrap();
    assert!(reported.status.success());
    assert_eq!(&reported.stdout, b"child IDs and process group matched\n");
    assert!(reported.stderr.is_empty());

    let replaced = Command::new(&executable).arg("replace").output().unwrap();
    assert!(replaced.status.success());
    assert_eq!(&replaced.stdout, b"replacement ran\n");
    assert!(replaced.stderr.is_empty());

    let mut command = Command::new("/bin/sh");
    // SAFETY: a raw OS error is constructed without allocating.
    unsafe { command.before_exec(|| Err(Error::from_raw_os_error(2))) };
    let error = command.spawn().err().unwrap();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    println!("Unix CommandExt launch options");
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64"))))]
fn main() {}
