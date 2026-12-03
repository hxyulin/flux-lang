use std::marker::PhantomData;

trait Size: 'static {
    type Storage<T>;
}

struct Two;
impl Size for Two {
    type Storage<T> = [T; 2];
}

struct Array<T, N: Size>(N::Storage<T>);

struct Both<'a, 'b, T> {
    input: *const T,
    output: *mut T,
    marker: PhantomData<(&'a T, &'b mut T)>,
}

impl<'a, 'b, T> Both<'a, 'b, T> {
    unsafe fn from_raw(input: *const T, output: *mut T) -> Self {
        Self {
            input,
            output,
            marker: PhantomData,
        }
    }
}

struct State<'b, N: Size> {
    tail: Option<Array<u8, N>>,
    output: *mut Array<u8, N>,
    marker: PhantomData<&'b mut u8>,
}

impl<N: Size> State<'_, N> {
    fn tails(&mut self) -> Option<Both<'_, '_, Array<u8, N>>> {
        self.tail
            .as_ref()
            .map(|tail| unsafe { Both::from_raw(tail, self.output) })
    }
}

fn main() {
    let mut output = Array::<u8, Two>([7, 17]);
    let mut state = State {
        tail: Some(Array::<u8, Two>([11, 12])),
        output: &mut output,
        marker: PhantomData,
    };
    let tail = state.tails().unwrap();
    // SAFETY: both pointers refer to initialized arrays that remain live.
    unsafe {
        println!("{}", (*tail.input).0[0] + (*tail.output).0[1]);
    }
}
