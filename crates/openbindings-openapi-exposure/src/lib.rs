//! One statement of where an operation stands in HTTP gives two things: the OpenAPI 3.2 or 3.1
//! description and binding that callers use, and the reading of their requests. Each works
//! alone. The package README says which shapes there are, and what stays with the host.
//!
//! Nothing here calls an operation, listens, checks a sign-in, or knows a router, a tenant
//! or a runtime.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod describe;
mod existing;
mod exposed;
mod place;
mod representation;
mod request;
mod schemas;
mod shape;
mod targets;
mod text;

pub use describe::{Address, Described, Edition};
pub use existing::{Mounted, Mounts};
pub use exposed::{Exposed, Exposures, Found};
pub use place::Place;
pub use representation::Representation;
pub use request::{At, Refused, Undeclared};
pub use targets::{Reassigned, Target, clashes, reassigned};

/// What a request at some place cannot say. It is refused until the author accepts it, for
/// one operation or for a whole set. [`Exposures::notes`] then names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Loss {
    /// A call without input arrives with `{}`.
    NoInput,
    /// `null` and an empty list in the query or a header are sent as nothing, so the member
    /// arrives as left out. A `null` inside a list is left out of it.
    Blank,
    /// The input has optional members that have no place in the request.
    Members,
}

/// Whose limit it is that something cannot be offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// OpenAPI has no way to say it.
    OpenApi,
    /// The OpenAPI kind does not do it.
    Kind,
    /// This package does not do it. Another host could.
    Package,
    /// What the author stated does not fit the operation, or itself.
    Mapping,
}

/// One reason why nothing is offered. Its text names the limit.
#[derive(Clone, Debug)]
pub struct Unfit {
    /// The operation's key, where the reason is about one.
    pub operation: Option<String>,
    /// Whose limit it is.
    pub limit: Limit,
    /// The reason, for the author. It holds no value of a request.
    pub message: String,
}
impl Unfit {
    pub(crate) fn new(operation: &str, limit: Limit, message: impl Into<String>) -> Self {
        let (operation, message) = (Some(operation.to_owned()), message.into());
        Self {
            operation,
            limit,
            message,
        }
    }
    pub(crate) fn all(limit: Limit, message: impl Into<String>) -> Self {
        Self {
            operation: None,
            limit,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(operation) = &self.operation {
            write!(f, "{operation}: ")?;
        }
        let limit = match self.limit {
            Limit::OpenApi => "a limit of OpenAPI",
            Limit::Kind => "a limit of the OpenAPI kind",
            Limit::Package => "a limit of this package, not of OpenAPI",
            Limit::Mapping => "to be settled in the mapping",
        };
        write!(f, "{} ({limit})", self.message)
    }
}
impl std::error::Error for Unfit {}
