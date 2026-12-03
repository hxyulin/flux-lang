use std::ffi::CStr;
use std::panic::Location;

#[track_caller]
fn origin() -> &'static Location<'static> {
    Location::caller()
}

const fn as_c_str<'a>(location: &Location<'a>) -> &'a CStr {
    location.file_as_c_str()
}

fn main() {
    let line = line!() + 1;
    let location = origin();
    assert_eq!(location.line(), line);
    assert_eq!(location.file(), file!());
    assert_eq!(as_c_str(location).to_bytes(), file!().as_bytes());
    assert_eq!(as_c_str(location).to_bytes_with_nul().last(), Some(&0));
    assert_eq!(
        as_c_str(location).as_ptr().cast::<u8>(),
        location.file().as_ptr()
    );
    println!("terminated location filename");
}
