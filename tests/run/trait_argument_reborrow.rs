struct Map<T = u32>(T);

trait FromSlice<S>: Sized {
    fn convert(slice: S) -> Result<Self, u8>;
}

impl FromSlice<&[u32]> for Map {
    fn convert(slice: &[u32]) -> Result<Self, u8> {
        Ok(Map(slice[0]))
    }
}

fn load(values: &mut [u32]) -> Result<Map, u8> {
    let result = Map::convert(values)?;
    values[0] += 1;
    Ok(result)
}

struct Modify;

impl FromSlice<&[u32]> for Modify {
    fn convert(_: &[u32]) -> Result<Self, u8> {
        Ok(Modify)
    }
}

impl FromSlice<&mut [u32]> for Modify {
    fn convert(slice: &mut [u32]) -> Result<Self, u8> {
        slice[0] += 12;
        Ok(Modify)
    }
}

fn modify(values: &mut [u32]) {
    let _ = Modify::convert(values).unwrap();
}

fn main() {
    let mut values = [17, 29];
    println!("{}", load(&mut values).unwrap().0);
    assert_eq!(values, [18, 29]);
    modify(&mut values);
    assert_eq!(values, [30, 29]);
}
