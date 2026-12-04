struct S;
#[cfg(any())]
impl !Send for S {}
#[cfg(any())]
impl<T> !Sync for Wrapper<T> {}
#[cfg(any())]
impl !::core::marker::Send for S {}
