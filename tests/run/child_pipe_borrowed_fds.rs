use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio};

fn same_fd<T: AsFd + AsRawFd>(value: &T) {
    assert_eq!(value.as_fd().as_raw_fd(), value.as_raw_fd());
}

fn round_trip_fd<T: AsRawFd + IntoRawFd + From<OwnedFd> + Into<OwnedFd>>(pipe: T) -> T {
    let original = pipe.as_raw_fd();
    let owned: OwnedFd = pipe.into();
    let raw = T::from(owned).into_raw_fd();
    assert_eq!(raw, original);
    // SAFETY: into_raw_fd transfers sole ownership of the open pipe.
    T::from(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn main() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat; printf error >&2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input: ChildStdin = round_trip_fd(child.stdin.take().unwrap());
    let output: ChildStdout = round_trip_fd(child.stdout.take().unwrap());
    let error: ChildStderr = round_trip_fd(child.stderr.take().unwrap());
    same_fd(&input);
    same_fd(&output);
    same_fd(&error);
    child.stdout = Some(output);
    child.stderr = Some(error);
    input.write_all(b"hello").unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"hello");
    assert_eq!(output.stderr, b"error");
    println!("pipes borrowed");
}
