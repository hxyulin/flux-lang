#![allow(long_running_const_eval)]

const fn hash(bytes: &[u8]) -> u32 {
    let mut hash = 5381u32;
    let mut i = 0;
    while i < bytes.len() {
        hash = hash.wrapping_mul(33) ^ bytes[i] as u32;
        i += 1;
    }
    hash
}

const fn build() -> (u32, u64, u32) {
    let mut bytes = [0u8; 5000];
    let mut i = 0;
    while i < bytes.len() {
        bytes[i] = (i % 7) as u8;
        i += 1;
    }
    let digest = hash(&bytes);

    let mut words = [0u32; 1_000];
    let mut pass = 0;
    while pass < 20 {
        let view = &mut words;
        let mut i = 0;
        while i < view.len() {
            view[i] += 1;
            i += 1;
        }
        pass += 1;
    }

    let mut sort = [0u32; 800];
    let mut i = 0;
    while i < sort.len() {
        sort[i] = ((i * 7919) % 1009) as u32;
        i += 1;
    }
    let mut end = sort.len();
    while end > 1 {
        let mut i = 1;
        while i < end {
            if sort[i - 1] > sort[i] {
                sort.swap(i - 1, i);
            }
            i += 1;
        }
        end -= 1;
    }
    (digest, words[999] as u64, sort[400])
}

const RESULT: (u32, u64, u32) = build();

fn main() {
    println!("{:?}", RESULT);
}
