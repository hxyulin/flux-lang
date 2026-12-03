use std::cell::{Cell, OnceCell, RefCell};
use std::io::{self, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::process::{Command, Stdio};

thread_local! {
    static CELL: Cell<u32> = const { Cell::new(7) };
    static REF_CELL: RefCell<String> = RefCell::new(String::from("thread local"));
}

fn into_unbounded_reader<R>(reader: io::BufReader<R>) -> R {
    reader.into_inner()
}

fn main() {
    let executable = std::env::current_exe().unwrap();
    let mode = std::env::args().nth(1);
    match mode.as_deref() {
        Some("emit") => {
            println!("out");
            eprintln!("err");
            return;
        }
        Some("relay") => {
            assert!(
                Command::new(&executable)
                    .arg("emit")
                    .stderr(io::stdout())
                    .stdout(io::stderr())
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        Some("read") => {
            let mut data = String::new();
            io::stdin().read_to_string(&mut data).unwrap();
            print!("{data}");
            return;
        }
        _ => {}
    }

    let mut text = String::with_capacity(40);
    text.push_str("aβγd");
    let capacity = text.capacity();
    let mut drain = text.drain(1..5);
    println!(
        "{:?} {:?} {:?}",
        drain.next_back(),
        AsRef::<[u8]>::as_ref(&drain),
        AsRef::<str>::as_ref(&drain)
    );
    drop(drain);
    println!("{text} {}", text.capacity() == capacity);
    std::mem::forget(text.drain(..1));
    println!("{text}");

    let mut values =
        MaybeUninit::<[String; 2]>::from([MaybeUninit::new("first".into()), MaybeUninit::uninit()]);
    AsMut::<[MaybeUninit<String>; 2]>::as_mut(&mut values)[1].write("second".into());
    let [first, second] = <[MaybeUninit<String>; 2]>::from(values);
    // SAFETY: both array slots have been initialized exactly once.
    let values = unsafe { [first.assume_init(), second.assume_init()] };
    println!("{:?}", values);
    let cells = Cell::new([2, 3]);
    AsRef::<[Cell<i32>]>::as_ref(&cells)[1].set(8);
    let one = OnceCell::from(5);
    println!(
        "{:?} {} {}",
        cells.get(),
        one == OnceCell::from(5),
        one == OnceCell::new()
    );

    let routed = Command::new(&executable).arg("relay").output().unwrap();
    println!(
        "{} {:?} {:?}",
        routed.status.success(),
        routed.stdout,
        routed.stderr
    );
    let (mut reader, writer) = io::pipe().unwrap();
    assert!(
        Command::new(&executable)
            .arg("emit")
            .stdout(writer)
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    let mut data = String::new();
    reader.read_to_string(&mut data).unwrap();
    println!("{data:?}");
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(b"through stdin").unwrap();
    drop(writer);
    let output = Command::new(&executable)
        .arg("read")
        .stdin(reader)
        .output()
        .unwrap();
    println!("{:?}", String::from_utf8(output.stdout).unwrap());

    let child = Command::new(executable)
        .arg("read")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.as_ref().unwrap();
    let buffers = [IoSlice::new(b"shared"), IoSlice::new(b" child input")];
    let written = input.write_vectored(&buffers).unwrap();
    input.write_all(b"!").unwrap();
    let output = child.wait_with_output().unwrap();
    println!("{written} {:?}", String::from_utf8(output.stdout).unwrap());
    let empty = io::empty();
    let sink = io::sink();
    println!(
        "{} {}",
        (&empty).write_vectored(&buffers).unwrap(),
        (&sink).write_vectored(&buffers).unwrap()
    );
    let reader = io::BufReader::new(&b"reader"[..]);
    println!("{:?}", into_unbounded_reader(reader));
    CELL.update(|value| value + 2);
    println!(
        "{} {} {:?} {:?}",
        CELL.take(),
        CELL.get(),
        REF_CELL.take(),
        REF_CELL.take()
    );
    println!(
        "{:?} {:?}",
        REF_CELL.replace(String::from("new value")),
        REF_CELL.take()
    );
}
