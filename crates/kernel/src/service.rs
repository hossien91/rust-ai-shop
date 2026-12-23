use std::any::Any;

/// A value that can be registered in the [`crate::Registry`] and looked up by
/// name later. Any `Send + Sync` type is a service; the type itself is the
/// interface, so plugins share the concrete types they agree on.
pub trait Service: Any + Send + Sync {}

impl<T: Any + Send + Sync> Service for T {}
