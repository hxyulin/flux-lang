use std::{error::Error, sync::Arc};

fn message(reason: impl Into<String>) -> Arc<dyn Error + Send + Sync> {
    Arc::from(Box::from(reason.into()))
}

trait Label {
    fn number(&self) -> u8;
}

impl Label for u8 {
    fn number(&self) -> u8 {
        *self
    }
}

fn main() {
    let sized: Box<dyn Label> = Box::from(42u8);
    println!("{} {}", message("reason"), sized.number());
}
