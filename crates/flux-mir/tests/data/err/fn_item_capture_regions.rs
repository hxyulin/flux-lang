//! A captured function item's lifetimes say nothing about the other captures.
fn id<T>(x: T) -> T {
    x
}

fn assigned() {
    let f = id::<&u8>;
    let c0 = 0u8;
    let mut slot: &u8 = &c0;
    let mut data = (1u8, &c0);
    {
        let s = &mut slot;
        let t = &mut data;
        let c = move || {
            let g = f;
            let _ = g;
            let s2 = s;
            let t2 = t;
            *s2 = &t2.0;
        };
        c();
    }
    data.0 = 9;
    println!("{}", slot);
}

fn dropped() {
    let f = id::<&u8>;
    let c0 = String::from("init");
    let mut slot: &String = &c0;
    {
        let mut data = (String::from("freed"), &c0);
        let s = &mut slot;
        let t = &mut data;
        let c = move || {
            let g = f;
            let _ = g;
            let s2 = s;
            let t2 = t;
            *s2 = &t2.0;
        };
        c();
    }
    let other = String::from("OTHER");
    println!("{} {}", slot, other);
}

fn main() {
    assigned();
    dropped();
}
