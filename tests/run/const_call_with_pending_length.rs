type Encoded = u128;

struct Config(u8);

impl Config {
    const DEFAULT: Self = Self(42);

    const fn encode(&self) -> Encoded {
        let mut bytes = [0; Encoded::BITS as usize / 8];
        bytes[15] = self.0;
        Encoded::from_be_bytes(bytes)
    }
}

struct Format<const N: Encoded = { Config::DEFAULT.encode() }>;

const DEFAULT: Encoded = Config::DEFAULT.encode();

impl Format<DEFAULT> {
    const DEFAULT: Self = Self;
}

fn value<const N: Encoded>(_: Format<N>) -> Encoded {
    N
}

fn main() {
    println!("{}", value(Format::DEFAULT));
}
