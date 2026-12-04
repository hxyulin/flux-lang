// Arrays of equal numbers may be large, and `recursion_limit` bounds how
// deep constant evaluation may call.
#![recursion_limit = "600"]

const N: usize = 1 << 21;

static ZEROS: [u8; 1 << 25] = [0; 1 << 25];
static ONES: [u32; N] = [u32::MAX; N];
static FLOATS: [f64; N] = [0.0; N];
static FLAGS: [bool; N] = [true; N];
static MIXED: [u32; N] = [7; N];
static SLICE: &[u8] = &[3; N];
static NESTED: [[u8; N]; 3] = [[1; N], [2; N], [0; N]];

struct Arena {
    head: usize,
    bytes: [u8; N],
    tail: (u8, [u16; N]),
}

static ARENA: Arena = Arena {
    head: 5,
    bytes: [9; N],
    tail: (4, [0x0101; N]),
};

const BYTES: [u8; N] = [6; N];
const ELEMENT: u8 = BYTES[77];
const REST: &[u8] = &BYTES;
const LENGTHS: usize = BYTES.len() + REST.len() + REST.split_at(10).1.len();
const ENDS: u8 = match &BYTES {
    [a, .., b] => *a + *b,
};
const TABLE: [u32; N] = {
    let mut table = [0u32; N];
    let mut i = 0;
    while i < 1000 {
        table[i * 1000] = i as u32;
        i += 1;
    }
    table
};

const fn pass(bytes: [u8; N]) -> [u8; N] {
    bytes
}

static PASSED: [u8; N] = pass([8; N]);

const fn depth(n: u32) -> u32 {
    if n == 0 { 0 } else { 1 + depth(n - 1) }
}

const DEEP: u32 = depth(598);

fn main() {
    println!(
        "{} {} {} {} {}",
        ZEROS[5],
        ONES[N - 1],
        FLOATS[9],
        FLAGS[8],
        MIXED[11]
    );
    println!("{} {}", SLICE.len(), SLICE[N - 1]);
    println!("{} {} {}", NESTED[0][1], NESTED[1][N - 1], NESTED[2][4]);
    println!(
        "{} {} {} {}",
        ARENA.head,
        ARENA.bytes[N - 1],
        ARENA.tail.0,
        ARENA.tail.1[N - 1]
    );
    println!(
        "{ELEMENT} {LENGTHS} {ENDS} {} {} {}",
        TABLE[5000], TABLE[5001], PASSED[1]
    );
    let local: &'static [u8] = &[0; N];
    println!(
        "{} {}",
        local.len(),
        local.iter().map(|&b| u64::from(b)).sum::<u64>()
    );
    println!("{DEEP}");
}
