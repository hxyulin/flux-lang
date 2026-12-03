//! Errors expose formatting and an optional underlying cause.

pub trait Error: crate::fmt::Debug + crate::fmt::Display {
    #[deprecated(note = "use the Display impl or to_string()")]
    fn description(&self) -> &str { "description() is deprecated; use Display" }

    #[deprecated(note = "replaced by Error::source, which can support downcasting")]
    fn cause(&self) -> crate::option::Option<&dyn Error> {
        self.source()
    }

    #[doc(hidden)]
    fn type_id(&self, _: private::Internal) -> crate::any::TypeId where Self: 'static {
        crate::any::TypeId::of::<Self>()
    }

    fn source(&self) -> crate::option::Option<&(dyn Error + 'static)> {
        crate::option::Option::None
    }
}

impl Error for ! {}

impl<T: Error + ?Sized> Error for &T {
    #[allow(deprecated)]
    fn cause(&self) -> crate::option::Option<&dyn Error> {
        Error::cause(*self)
    }

    fn source(&self) -> crate::option::Option<&(dyn Error + 'static)> {
        Error::source(*self)
    }
}

mod private { pub struct Internal; }
impl dyn Error + 'static {
    pub fn is<T: Error + 'static>(&self) -> bool {
        self.type_id(private::Internal) == crate::any::TypeId::of::<T>()
    }
    pub fn downcast_ref<T: Error + 'static>(&self) -> Option<&T> {
        if self.is::<T>() {
            // SAFETY: the sealed dynamic identity proves that the data is T.
            Some(unsafe { &*(self as *const dyn Error as *const T) })
        } else { None }
    }
    pub fn downcast_mut<T: Error + 'static>(&mut self) -> Option<&mut T> {
        if self.is::<T>() {
            // SAFETY: identity proves T; the receiver guarantees exclusive access.
            Some(unsafe { &mut *(self as *mut dyn Error as *mut T) })
        } else { None }
    }
}

macro_rules! auto_error_downcast {
    ($object:ty) => {
        impl $object {
            pub fn is<T: Error + 'static>(&self) -> bool { <dyn Error>::is::<T>(self) }
            pub fn downcast_ref<T: Error + 'static>(&self) -> Option<&T> {
                <dyn Error>::downcast_ref::<T>(self)
            }
            pub fn downcast_mut<T: Error + 'static>(&mut self) -> Option<&mut T> {
                <dyn Error>::downcast_mut::<T>(self)
            }
        }
    };
}
auto_error_downcast!(dyn Error + Send);
auto_error_downcast!(dyn Error + Send + Sync);
