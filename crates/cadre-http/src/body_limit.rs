use cadre_route::{MethodMarker, PageBinding, Params, RouteBinding};

pub use topcoat::router::BodyLimit;

/// Exact byte cap set through [`RouteBodyLimitExt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyLimitBytes(pub usize);

/// Configures Topcoat's buffering extractors and records the cap in route context.
pub trait RouteBodyLimitExt: Sized {
    /// Sets the maximum number of request body bytes the extractors will accept.
    #[must_use]
    fn body_limit(self, max_bytes: usize) -> Self;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List>
    RouteBodyLimitExt for RouteBinding<M, P, S, N>
{
    fn body_limit(self, max_bytes: usize) -> Self {
        self.with(BodyLimit::max(max_bytes))
            .with(BodyLimitBytes(max_bytes))
    }
}

impl<P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> RouteBodyLimitExt
    for PageBinding<P, S, N>
{
    fn body_limit(self, max_bytes: usize) -> Self {
        self.with(BodyLimit::max(max_bytes))
            .with(BodyLimitBytes(max_bytes))
    }
}
