fn main() {
    let shared = [String::from("first"), String::from("second")];
    let copied = Vec::from(&shared);
    assert_eq!(copied.as_slice(), shared.as_slice());
    let mut array = [17, 29];
    let exclusive = Vec::from(&mut array);
    let slice = Vec::from(array.as_mut_slice());
    assert_eq!(exclusive, slice);
    let mut empty: [u32; 0] = [];
    assert!(Vec::from(&empty).is_empty());
    assert!(Vec::from(&mut empty).is_empty());

    let mut backwards = [0, 3, 0, 4, 5, 0];
    {
        let mut iter = backwards.rsplit_mut(|x| *x == 0);
        println!("{:?} {:?}", iter.size_hint(), iter.next());
        assert!(iter.next_back().unwrap().is_empty());
        let middle = iter.next().unwrap();
        middle.copy_from_slice(&[17, 29]);
        assert_eq!(iter.next(), Some(&mut [3][..]));
        assert!(iter.next().is_none());
        assert_eq!(iter.size_hint(), (0, Some(0)));
    }
    let mut forward = backwards;
    let mut pieces = forward.splitn_mut(2, |x| *x == 0);
    assert_eq!(pieces.size_hint(), (1, Some(2)));
    assert!(pieces.next().unwrap().is_empty());
    assert_eq!(pieces.next().unwrap(), &[3, 0, 17, 29, 0]);
    assert!(pieces.next().is_none());
    let mut pieces = backwards.rsplitn_mut(2, |x| *x == 0);
    assert!(pieces.next().unwrap().is_empty());
    assert_eq!(pieces.next().unwrap(), &[0, 3, 0, 17, 29]);
    assert!(pieces.next().is_none());
    assert!(backwards.splitn_mut(0, |_| unreachable!()).next().is_none());
    let whole = backwards.rsplitn_mut(1, |_| unreachable!()).next().unwrap();
    println!("{:?}", whole);
}
