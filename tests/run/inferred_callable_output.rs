use std::task::{Context, Poll, Waker};

enum Output<A, B> {
    First(A),
    Second(B),
}

fn choose(mode: bool) -> &'static str {
    let mut first = |_: &mut Context<'_>| {
        if mode {
            Poll::Ready(Output::First("first"))
        } else {
            Poll::Pending
        }
    };
    let mut second = |_: &mut Context<'_>| Poll::Ready(Output::Second(()));
    let first: &mut dyn FnMut(&mut Context<'_>) -> Poll<_> = &mut first;
    let second: &mut dyn FnMut(&mut Context<'_>) -> Poll<_> = &mut second;
    let mut pollers = [first, second];
    let mut cx = Context::from_waker(Waker::noop());
    for poller in &mut pollers {
        match poller(&mut cx) {
            Poll::Ready(Output::First(value)) => return value,
            Poll::Ready(Output::Second(())) => return "second",
            Poll::Pending => {}
        }
    }
    unreachable!()
}

fn main() {
    println!("{} {}", choose(true), choose(false));
}
