#[cfg(target_arch = "aarch64")]
#[repr(C, packed(4))]
struct Record {
    tag: u32,
    value: u64,
}

#[cfg(target_arch = "aarch64")]
extern "C" fn change(record: Record) -> Record {
    Record {
        tag: record.tag + 1,
        value: record.value * 2,
    }
}

#[cfg(target_arch = "aarch64")]
fn main() {
    let Record { tag, value } = change(Record { tag: 8, value: 21 });
    println!("{tag} {value}");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
