use std::borrow::Cow;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::iter::FusedIterator;
use std::num::NonZeroU8;

fn exhausted<I: FusedIterator>(mut iter: I) -> bool {
    while iter.next().is_some() {}
    iter.next().is_none() && iter.next().is_none()
}

fn main() {
    let owned = CString::from(vec![
        NonZeroU8::new(b'a').unwrap(),
        NonZeroU8::new(b'b').unwrap(),
    ]);
    let parsed: CString = "ab".parse().unwrap();
    let borrowed: &CStr = &parsed[..];
    let tail = &borrowed[std::range::RangeFrom { start: 1 }];
    let cow: Cow<'_, CStr> = Cow::Borrowed(borrowed);
    println!(
        "{} {} {} {:?} {:?}",
        owned == borrowed,
        owned == cow,
        cow == owned,
        tail,
        &borrowed[2..]
    );
    let nul = "a\0b".parse::<CString>().unwrap_err();
    println!("{} {:?}", nul.nul_position(), nul.into_vec());

    let raw = owned.clone().into_raw();
    // SAFETY: raw is still the live allocation returned by into_raw.
    let recovered = unsafe { CString::from_raw(raw) };
    let boxed = recovered.into_boxed_c_str();
    println!(
        "{:?} {:?}",
        CString::from(boxed).into_bytes_with_nul(),
        owned.into_bytes()
    );

    let mut os: OsString = [OsStr::new("α"), OsStr::new("b")].into_iter().collect();
    os[..].make_ascii_uppercase();
    let own: OsString = ["c".parse::<OsString>().unwrap(), "d".into()]
        .into_iter()
        .collect();
    let mixed: OsString = [Cow::Owned(own), Cow::Borrowed(OsStr::new("e"))]
        .into_iter()
        .collect();
    println!("{:?} {:?}", &os[..], mixed);

    let mut repeated = std::iter::repeat(7).take(2);
    let initial = repeated.len();
    repeated.next();
    println!(
        "{} {} {}",
        initial,
        repeated.len(),
        std::iter::repeat_with(|| 11).take(3).len()
    );
    let mut data = [1, 2, 3, 4, 5];
    println!(
        "{} {} {} {}",
        exhausted(data.chunks_mut(2)),
        exhausted(data.windows(3)),
        exhausted(data.into_iter()),
        exhausted(std::iter::repeat_n(9, 2))
    );
    println!(
        "{} {} {} {}",
        exhausted("α β".split_whitespace()),
        exhausted("α".chars()),
        exhausted("β".char_indices()),
        exhausted("γ".bytes())
    );
}
