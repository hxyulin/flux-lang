use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    for fork in [false, true] {
        let mut child = Command::new("/bin/sh");
        child
            .arg0("ignored")
            .arg0("caller-name")
            .args(["-c", "printf %s \"$0\""]);
        assert_eq!(child.get_program(), "/bin/sh");
        assert_eq!(child.get_args().count(), 2);
        if fork {
            // SAFETY: this hook only returns a success value.
            unsafe {
                child.pre_exec(|| Ok(()));
            }
        }
        println!("{child:?}\n{child:#?}");
        let output = child.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"caller-name");
    }
    assert!(Command::new("/bin/sh").arg0("bad\0argv0").output().is_err());
}
