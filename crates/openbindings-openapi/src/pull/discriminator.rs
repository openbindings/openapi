//! Authoring notices for the Swagger 2.0 `discriminator`s a target's request body schema
//! reaches, read through the `readOnly` check's own graph
//! ([`ReadOnly::discriminators`]). One reports a discriminator its schema's `required` does
//! not list (Swagger 2.0 §6.4.18.1). Another reports a name that the entry document and the
//! resource declaring a discriminator both define, each definition the discriminating schema
//! or inheriting it, and says which one a value of that name selects. The notices change no
//! status, proposal or call. A body schema the check cannot read within
//! `limits.schema_fact_work` gets none.
use super::{J, Row, notice};
use crate::invocation::read_only::ReadOnly;
use crate::stop::{Stop, quoted};
use crate::{Error, Remedy, analysis};
use openbindings_source_pull::CancellationToken;

const NOT_REQUIRED: &str = "discriminator-not-required";
const NAME_SHARED: &str = "discriminator-name-shared";

/// The notices of the discriminators `unit`'s Swagger 2.0 request body schema reaches,
/// under a `work` budget. Those of a missing `required` entry come first, and each kind
/// follows the order the schema reaches them.
pub(super) fn notices(
    prepared: &analysis::Prepared,
    unit: &analysis::Unit,
    work: usize,
    control: &CancellationToken,
) -> Result<Vec<Row>, Error> {
    let schema = (unit.pull_profile().ok())
        .filter(|profile| profile.kind == crate::Kind::Swagger20)
        .and_then(|profile| profile.body.as_ref()?.swagger_body());
    let Some(schema) = schema else {
        return Ok(Vec::new());
    };
    let (cancellation, relay) = crate::relay(control);
    let found =
        ReadOnly::new(&prepared.document, control, &cancellation, work).discriminators(schema);
    drop(relay);
    let found = match found {
        Ok(found) => found,
        Err(Stop::Ended(_)) => return Err(Error::cancelled()),
        Err(Stop::Refused(_)) => return Ok(Vec::new()),
    };
    let mut rows = Vec::new();
    for unlisted in found.unlisted {
        let at = crate::needs::quoted_pointer(&unlisted.at);
        let property = quoted(&unlisted.property);
        let place = if unlisted.entry {
            ""
        } else {
            " in another supplied resource"
        };
        let message = format!(
            "The Swagger 2.0 schema at {at}{place} declares {property} as its discriminator but omits it from required (Swagger 2.0 §6.4.18.1). A call still reads a supplied {property} value. Only a value naming an inheriting definition of the entry document selects a subtype, and a body holding a readOnly property of that definition is still refused."
        );
        let remedy = unlisted.entry.then(|| Remedy::description(unlisted.at));
        rows.push(notice("code", NOT_REQUIRED, &message, &remedy, Row::new()));
    }
    for shared in found.shared {
        let name = quoted(&shared.name);
        let message = format!(
            "The entry document and the resource that declares the discriminator both define {name}. A supplied value of {name} selects the entry document's definition."
        );
        let details = Row::from([
            ("entryDefinition", J::str(&shared.entry)),
            ("otherDefinition", J::str(&shared.other)),
        ]);
        rows.push(notice("code", NAME_SHARED, &message, None, details));
    }
    Ok(rows)
}
