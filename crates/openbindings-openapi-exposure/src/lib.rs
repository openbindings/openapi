//! One statement of where an operation stands in HTTP gives two things: the OpenAPI 3.2 or 3.1
//! description and binding that callers use, and the reading of their requests. Each works
//! alone. The package README says which shapes there are, and what stays with the host.
//!
//! Nothing here calls an operation, listens, checks a sign-in, or knows a router, a tenant
//! or a runtime.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod accept;
mod answer;
mod declared;
mod decode;
mod describe;
mod existing;
mod exposed;
// Read by their tests alone until a place can ask for a form.
#[cfg_attr(not(test), expect(dead_code))]
mod form;
mod logins;
#[cfg_attr(not(test), expect(dead_code))]
mod multipart;
mod parameters;
mod place;
mod representation;
mod schemas;
mod shape;
mod split;
mod targets;
mod text;

pub use answer::{Reply, Undeclared};
pub use decode::{At, Refused};
pub use describe::{Address, Described, Edition};
pub use existing::{Mount, Mounted, Mounts};
pub use exposed::{Exposed, Exposures, Found};
pub use logins::Logins;
pub use parameters::Style;
pub use place::Place;
pub use representation::Representation;
pub use targets::{Reassigned, Set, Target, clashes, reassigned};

/// What a request at some place cannot say. It is refused until the author accepts it, for
/// one operation or for a whole set. [`Exposures::notes`] then names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Loss {
    /// A call without input arrives with `{}`.
    NoInput,
    /// `null`, an empty list and an empty object outside the body are sent as nothing, so the
    /// member arrives as left out. A `null` inside a list or an object is left out of it.
    Blank,
    /// Under [`Style::reserved`] a percent sign with two hex digits in a text is sent as it is,
    /// so `%2F` arrives as `/`. Where such octets are no UTF-8, as in `%FF`, the request is
    /// refused with 400.
    Escapes,
    /// The input has optional members that have no place in the request.
    Members,
    /// An existing binding does not map an optional parameter or body that its source declares.
    /// A request that has it is refused with 400. Where the binding reads the same name as a part
    /// of a member, or the whole `Cookie` header can hold it, it is not refused, and
    /// [`Mounts::notes`] names both.
    Parameters,
    /// The input says something of several members together, and they stand in several parts
    /// of the request, or this package finds no part that can say it. So the OpenAPI document
    /// allows requests that are no input. The OBI still says it. The same holds for an output with
    /// [`Place::response_header`]: the document then allows answers that are no output.
    Constraint,
    /// A caller that asks for one value where the operation can give several
    /// ([`Place::also_respond_as`] beside [`Place::lines`] or [`Place::events`]) gets a failure
    /// **after** the operation has run, if it gives no value or more than one. Programs that
    /// have only the OpenAPI document often take `application/json` first, and are led there.
    LateFailure,
}

/// Whose limit it is that something cannot be offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Limit {
    /// OpenAPI has no way to say it.
    OpenApi,
    /// The OpenAPI kind does not do it.
    Kind,
    /// This package does not do it. Another host might.
    Package,
    /// What the author stated does not fit the operation, or itself.
    Mapping,
}

/// One reason why nothing is offered. Its text names the limit.
#[derive(Clone, Debug)]
#[non_exhaustive]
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
            Limit::Package => "a limit of this package",
            Limit::Mapping => "to be settled in the mapping",
        };
        write!(f, "{} ({limit})", self.message)
    }
}
impl std::error::Error for Unfit {}
