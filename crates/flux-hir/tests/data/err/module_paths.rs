mod inner {
    fn values() {
        let _ = super;
        super();
        match 1 { super => {} }
        match 1 { 0..=crate => {} _ => {} }
    }
}

fn structs() {
    let _ = crate {};
    let crate {} = 1;
    let crate(..) = 1;
    let super {} = 1;
}
