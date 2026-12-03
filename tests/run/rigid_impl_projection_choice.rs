trait TypeKind {
    type Kind;
}

trait Interface: Default {}
struct InterfaceKind;
struct CloneKind;
struct CopyKind;

trait Decode<T: TypeKind, Kind = <T as TypeKind>::Kind>: TypeKind + Sized {
    type Abi;
    fn from_abi(value: Self::Abi) -> Result<Self, ()>;
}

impl<T: Interface> TypeKind for T {
    type Kind = InterfaceKind;
}

impl<T: TypeKind<Kind = InterfaceKind> + Default> Decode<T, InterfaceKind> for T {
    type Abi = u8;

    fn from_abi(value: u8) -> Result<Self, ()> {
        if value == 7 { Ok(Self::default()) } else { Err(()) }
    }
}

impl<T: TypeKind<Kind = CloneKind> + Default> Decode<T, CloneKind> for T {
    type Abi = ();

    fn from_abi(_: ()) -> Result<Self, ()> { Err(()) }
}

impl<T: TypeKind<Kind = CopyKind> + Default> Decode<T, CopyKind> for T {
    type Abi = Self;

    fn from_abi(value: Self) -> Result<Self, ()> { Ok(value) }
}

fn decode<T: Interface>(value: u8) -> Result<T, ()> {
    Decode::from_abi(value)
}

#[derive(Default)]
struct Message(u8);
impl Interface for Message {}

fn main() {
    println!("{} {}", decode::<Message>(7).unwrap().0, decode::<Message>(9).is_err());
}
