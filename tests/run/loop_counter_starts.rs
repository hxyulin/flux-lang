//! Loops whose counter starts anywhere, counts down, or goes on after the
//! test that would have ended it. An optimized build counts some of them up
//! from 0, which must keep every iteration.

use std::hint::black_box;

/// Two values that grow alike from different starts.
fn shifted(start: u64, bound: u64, first: u64, out: &mut Vec<u64>) -> (u64, u64) {
    let (mut at, mut value) = (start, first);
    while at < bound {
        out.push(value ^ at);
        at += 1;
        value = value.wrapping_add(1);
    }
    (at, value)
}

fn copied(from: &[u32], start: usize, end: usize, to: &mut [u32]) -> usize {
    let (mut source, mut target) = (start, 0);
    while source < end {
        to[target] = from[source].wrapping_mul(3);
        source += 1;
        target += 1;
    }
    target
}

fn filled(mut left: usize, value: u16, out: &mut [u16]) -> usize {
    let mut at = 0;
    while left != 0 {
        out[at] = value;
        at += 1;
        left -= 1;
    }
    at
}

/// Ends below its bound, so a start above it has to wrap first.
fn wrapped(start: u32, bound: u32, out: &mut Vec<u32>) -> (u32, u32) {
    let (mut at, mut rounds) = (start, 7u32);
    while at >= bound {
        out.push(rounds);
        at = at.wrapping_add(1);
        rounds += 1;
    }
    (at, rounds)
}

/// Passes 0 and goes on.
fn passed_zero(start: u32, rounds: u32) -> (u32, u32) {
    let (mut left, mut round, mut zeros) = (start, 0, 0);
    loop {
        if left == 0 {
            zeros += 1;
        }
        if round == rounds {
            return (left, zeros);
        }
        left = left.wrapping_sub(1);
        round += 1;
    }
}

fn main() {
    for (start, bound) in [(0, 0), (0, 9), (3, 20), (20, 3), (5, 5), (u64::MAX - 4, u64::MAX)] {
        let mut out = Vec::new();
        let ends = shifted(black_box(start), black_box(bound), black_box(100), &mut out);
        println!("{start} {bound}: {ends:?} {out:?}");
    }
    let from: Vec<u32> = (0..40).map(|i| i * i).collect();
    for (start, end) in [(0, 40), (7, 33), (12, 12), (30, 4), (39, 40)] {
        let mut to = [0; 40];
        let count = copied(black_box(&from), black_box(start), black_box(end), &mut to);
        println!("{start} {end}: {count} {:?}", &to[..count + 1.min(40 - count)]);
    }
    for left in [0, 1, 8, 31] {
        let mut out = [0; 32];
        let count = filled(black_box(left), black_box(9), &mut out);
        println!("{left}: {count} {out:?}");
    }
    for (start, bound) in [(u32::MAX - 5, 3), (2, 3), (u32::MAX, 1), (u32::MAX - 2, u32::MAX)] {
        let mut out = Vec::new();
        let ends = wrapped(black_box(start), black_box(bound), &mut out);
        println!("{start} {bound}: {ends:?} {out:?}");
    }
    for (start, rounds) in [(0, 0), (4, 3), (4, 9), (0, 5)] {
        println!("{start} {rounds}: {:?}", passed_zero(black_box(start), black_box(rounds)));
    }
    let mut grown = vec![1u16; black_box(3)];
    grown.resize(black_box(29), 6);
    grown.resize(black_box(5), 8);
    grown.extend((black_box(4)..black_box(21)).map(|i| i * 2));
    println!("{grown:?}");
}
