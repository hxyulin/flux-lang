trait Protocol {
    type Event;
}

struct Channel;

enum Event {
    Read { size: u32 },
    Write(u32),
    Closed,
}

impl Protocol for Channel {
    type Event = Event;
}

fn handle(event: &<Channel as Protocol>::Event) -> u32 {
    type Incoming = <Channel as Protocol>::Event;
    let read = || match event {
        Incoming::Read { size } => *size,
        Incoming::Write(size) => size + 1,
        Incoming::Closed => 0,
    };
    read()
}

fn main() {
    println!(
        "{} {} {}",
        handle(&Event::Read { size: 10 }),
        handle(&Event::Write(20)),
        handle(&Event::Closed),
    );
}
