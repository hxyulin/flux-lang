use std::marker::PhantomPinned;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::rc::Rc;

struct Value {
    data: u32,
    _pin: PhantomPinned,
}

fn main() {
    let pinned = Rc::pin(Value {
        data: 47,
        _pin: PhantomPinned,
    });
    let other = pinned.clone();
    assert!(std::ptr::eq(pinned.as_ref().get_ref(), other.as_ref().get_ref()));
    drop(pinned);

    for owned in [false, true] {
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "printf child-stream"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pipe = writer.stdout.take().unwrap();
        let input = if owned {
            Stdio::from(OwnedFd::from(pipe))
        } else {
            // SAFETY: into_raw_fd transfers ownership of the open pipe.
            unsafe { Stdio::from_raw_fd(pipe.into_raw_fd()) }
        };
        let result = Command::new("/bin/cat").stdin(input).output().unwrap();
        assert!(result.status.success());
        assert!(writer.wait().unwrap().success());
        println!("{} {}", other.data, String::from_utf8(result.stdout).unwrap());
    }
}
