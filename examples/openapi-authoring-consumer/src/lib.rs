//! Public Rust consumer: check a proposed source, read what it offers through a pull,
//! and author an OBI with keys of the author's own choosing. Host instrumentation is
//! qualification-only.
use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_kind_description::{CheckSourceRequest, SourceCheckerExt};
use openbindings_openapi::{KIND_31, OpenApi};
use openbindings_source_pull::{CancellationToken, PullRequest, PullResult, SourcePullerExt};
use std::{collections::BTreeMap, error::Error};

/// The source key, operation key and binding key this author chooses; they intentionally
/// differ from the keys a pull offers.
pub const SOURCE: &str = "catalog-source";
pub const OPERATION: &str = "catalog.lookup";
pub const BINDING: &str = "catalog-binding";

/// The source entry the 3.1 kind stands behind for `data`: `document`, the description
/// embedded as a JSON object or as JSON text, and an optional absolute `location`.
pub async fn checked(provider: &OpenApi, data: &str) -> Result<JsonValue, Box<dyn Error>> {
    let request = CheckSourceRequest::new(KIND_31, Some(JsonValue::parse(data)?), None)?;
    let entry = provider
        .check_source(request, CancellationToken::new())
        .await
        .map_err(|_| "the source check did not complete")?
        .into_checked()
        .ok_or("the source is not one the kind stands behind")?;
    Ok(entry.value().value().clone())
}

/// What a source offers, read as a pull into a document holding only that source. An
/// application that only wants to know reads the report and keeps no addition.
pub async fn offered(
    provider: &OpenApi,
    entry: &JsonValue,
    control: CancellationToken,
) -> Result<PullResult, Box<dyn Error>> {
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"{SOURCE}":{}}}}}"#,
        entry.text()
    );
    let document = conformant(&text)?;
    let (result, _) = provider
        .pull_source(PullRequest::new(document, SOURCE), control)
        .await
        .map_err(|_| "the pull did not complete")?
        .into_pulled()
        .ok_or("the pull needs context")?;
    Ok(result)
}

/// Binding data for the target `pointer` names (`/paths/<path>/<method>`): the data the
/// pull offers for it, or, for a target the pull reports but this implementation does
/// not represent, the kind's `{path, method}` form, which the author writes by hand.
pub fn target(result: &PullResult, pointer: &str) -> Result<JsonValue, Box<dyn Error>> {
    let (path, method) = pointer
        .strip_prefix("/paths/")
        .and_then(|rest| rest.rsplit_once('/'))
        .ok_or("not an operation pointer")?;
    let path = path.replace("~1", "/").replace("~0", "~");
    let offered = result.additions().bindings().and_then(|bindings| {
        bindings
            .value()
            .view()
            .members()
            .into_iter()
            .flatten()
            .filter_map(|member| member.value.get("data"))
            .find(|data| {
                data.get("path").and_then(|v| v.as_str()).as_deref() == Some(&path)
                    && data.get("method").and_then(|v| v.as_str()).as_deref() == Some(method)
            })
            .map(|data| data.to_owned())
    });
    if let Some(data) = offered {
        return Ok(data);
    }
    let reported = result
        .report()
        .omitted()
        .into_iter()
        .flatten()
        .any(|entry| {
            entry
                .value()
                .value()
                .at("/details/target")
                .and_then(|v| v.as_str())
                .as_deref()
                == Some(pointer)
        });
    if !reported {
        return Err("selected target is not reported".into());
    }
    let data = BTreeMap::from([
        ("path", JsonValue::string(&path)?),
        ("method", JsonValue::string(method)?),
    ]);
    Ok(JsonValue::from_serializable(&data)?)
}

/// An OBI holding the checked source entry and one binding with `data`, under the
/// author's own keys, validated and reloaded from its text.
pub fn author(entry: JsonValue, data: JsonValue) -> Result<JsonValue, Box<dyn Error>> {
    let binding = BTreeMap::from([
        ("operation", JsonValue::string(OPERATION)?),
        ("source", JsonValue::string(SOURCE)?),
        ("data", data),
    ]);
    let document = BTreeMap::from([
        ("openbindings", JsonValue::string("0.2.0")?),
        (
            "operations",
            JsonValue::parse(format!(r#"{{"{OPERATION}":{{}}}}"#))?,
        ),
        (
            "sources",
            JsonValue::from_serializable(&BTreeMap::from([(SOURCE, entry)]))?,
        ),
        (
            "bindings",
            JsonValue::from_serializable(&BTreeMap::from([(
                BINDING,
                JsonValue::from_serializable(&binding)?,
            )]))?,
        ),
    ]);
    let encoded = JsonValue::from_serializable(&document)?;
    let reloaded = conformant(&encoded.text())?;
    assert_eq!(
        reloaded.binding(BINDING).unwrap().operation_key(),
        OPERATION
    );
    Ok(encoded)
}

/// Check, pull, choose an explicit target and author; partiality remains an application
/// decision.
pub async fn check_and_author(data: &str, target_ref: &str) -> Result<JsonValue, Box<dyn Error>> {
    let provider = OpenApi::default();
    let entry = checked(&provider, data).await?;
    let result = offered(&provider, &entry, CancellationToken::new()).await?;
    if !result.report().exhaustive() {
        return Err("inventory is partial; read the limitation before choosing".into());
    }
    let data = target(&result, target_ref)?;
    drop(provider);
    author(entry, data)
}

fn conformant(text: &str) -> Result<ConformantDocument, Box<dyn Error>> {
    Document::parse(text)?
        .validate()?
        .conformant()
        .ok_or_else(|| "the document does not conform".into())
}

#[cfg(all(target_arch = "wasm32", feature = "wasm-probe"))]
mod wasm {
    use super::*;
    use wasm_bindgen::prelude::*;
    fn refusal(error: Box<dyn Error>) -> JsValue {
        JsValue::from_str(&error.to_string())
    }
    /// The pull's report for a source of the 3.1 kind with `data`.
    #[wasm_bindgen(js_name=pullSource)]
    pub async fn pull_source(data: String, cancelled: bool) -> Result<String, JsValue> {
        let provider = OpenApi::default();
        let entry = checked(&provider, &data).await.map_err(refusal)?;
        drop(data);
        let control = CancellationToken::new();
        if cancelled {
            control.cancel();
        }
        let result = offered(&provider, &entry, control)
            .await
            .map_err(|_| JsValue::from_str("cancelled or refused"))?;
        drop(provider);
        Ok(result.value().value().text().into_owned())
    }
    #[wasm_bindgen(js_name=authorSource)]
    pub async fn author_source(data: String, target: String) -> Result<String, JsValue> {
        check_and_author(&data, &target)
            .await
            .map(|v| v.text().into_owned())
            .map_err(refusal)
    }
    #[wasm_bindgen(js_name=liveClientOwners)]
    pub fn client_owners() -> usize {
        dynamic_openapi_client::qualification::live_owners()
    }
    #[wasm_bindgen(js_name=liveSdkOwners)]
    pub fn sdk_owners() -> usize {
        openbindings_internal_json::backend::live_arenas()
    }
}
