use core::mem::transmute;

#[repr(u8)]
enum Packet {
    Data(u8) = 7,
    Control(u8) = 13,
}

#[repr(transparent)]
struct Borrowed(&'static u8);

const fn decode(bytes: [u8; 2]) -> Packet {
    unsafe { transmute(bytes) }
}

const fn tag(packet: &Packet) -> u8 {
    unsafe { *(packet as *const Packet).cast::<u8>() }
}

static BYTE: u8 = 31;
const DECODED: Packet = decode([7, 42]);
const TAG: u8 = tag(&Packet::Control(5));
const NICHE: Option<bool> = unsafe { transmute(2u8) };
const SOME: Option<Borrowed> = unsafe { transmute(&BYTE) };
const fn edit_float() -> f32 {
    let mut value = 0.0f32;
    let ptr = (&raw mut value).cast::<u32>();
    unsafe { ptr.write(0x3fc0_0000) };
    value
}

const EDITED: f32 = edit_float();
const ADDRESS: usize = unsafe { transmute(37usize as *const u8) };

fn main() {
    let data = match DECODED {
        Packet::Data(v) => v,
        Packet::Control(v) => v + 1,
    };
    let packet = Packet::Control(11);
    let Packet::Control(control) = packet else {
        panic!();
    };
    println!("{data} {control} {TAG} {NICHE:?} {} {ADDRESS} {EDITED}", *SOME.unwrap().0);
}
