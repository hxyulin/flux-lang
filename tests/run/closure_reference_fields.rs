use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

struct Lock(u32);

enum Guard<'a> {
    Named { lock: &'a Lock },
    Tuple(&'a Lock),
}

impl Lock {
    fn guard(&self) -> impl Future<Output = Guard<'_>> {
        poll_fn(|_| {
            if self.0 % 2 == 0 {
                Poll::Ready(Guard::Named { lock: self })
            } else {
                Poll::Ready(Guard::Tuple(self))
            }
        })
    }
}

fn inspect(lock: &Lock) {
    let mut guard = pin!(lock.guard());
    let mut context = Context::from_waker(Waker::noop());
    match guard.as_mut().poll(&mut context) {
        Poll::Ready(Guard::Named { lock }) => println!("named {}", lock.0),
        Poll::Ready(Guard::Tuple(lock)) => println!("tuple {}", lock.0),
        Poll::Pending => panic!(),
    }
}

fn main() {
    inspect(&Lock(42));
    inspect(&Lock(37));
}
