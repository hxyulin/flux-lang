cfg_select! {
    any() => { fn platform() -> u32 { missing() } }
    all() => { fn platform() -> u32 { 10 } }
    _ => { fn platform() -> u32 { 0 } }
}

fn main() {
    cfg_select! {
        all() => { let n = platform(); }
        _ => { let n = 0; }
    }
    let n = n + std::cfg_select! {
        any() => 0,
        all() => { 12 },
        _ => 100,
    };
    let mode = cfg_select! {
        debug_assertions => "debug",
        _ => "optimized",
    };
    println!("{mode} {n}");
}
