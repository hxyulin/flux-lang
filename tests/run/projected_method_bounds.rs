trait ReplyRequest {
    type Reply;

    fn reply(self) -> Self::Reply;
}

struct Cookie<'a, C: ?Sized, R> {
    connection: &'a C,
    reply: R,
}

trait RequestConnection {
    fn send<R>(&self, request: R) -> Cookie<'_, Self, <R as ReplyRequest>::Reply>
    where
        R: ReplyRequest,
    {
        Cookie {
            connection: self,
            reply: request.reply(),
        }
    }
}

impl<C: RequestConnection + ?Sized> RequestConnection for &C {
    fn send<R>(&self, request: R) -> Cookie<'_, Self, <R as ReplyRequest>::Reply>
    where
        R: ReplyRequest,
    {
        let cookie = (**self).send(request);
        Cookie {
            connection: self,
            reply: cookie.reply,
        }
    }
}

struct Connection;
impl RequestConnection for Connection {}

impl ReplyRequest for u8 {
    type Reply = u32;

    fn reply(self) -> u32 {
        u32::from(self) + 1
    }
}

fn main() {
    let connection = &Connection;
    let cookie = (&connection).send(41u8);
    assert!(std::ptr::eq(cookie.connection, &connection));
    println!("{}", cookie.reply);
}
