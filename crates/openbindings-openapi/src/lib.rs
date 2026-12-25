//! OpenAPI kind description, source checking, source pull and finite invocation.
//!
//! This optional adapter implements three private kinds, [`KIND_32`], [`KIND_31`] and
//! [`KIND_30`] for OpenAPI 3.2, 3.1 and 3.0 descriptions, and the experimental [`KIND_20`]
//! for Swagger 2.0 descriptions. Their meaning is documented in the package README; they are
//! not a published binding standard.
//! The `openbindings` crate remains unaware of OpenAPI, transport and operation effects.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod message;
mod analysis;
mod binding;
mod challenge;
mod content;
mod content_type;
mod context;
mod description;
mod diagnostic;
mod expression;
mod form;
mod form_schema;
mod formats;
mod invocation;
mod linkset;
mod media;
mod naming;
use message::Message;
pub use message::MessageSpan;
mod needs;
mod projection;
mod pull;
mod reason;
pub mod receivers;
mod redirect;
mod remedy;
mod request;
mod response;
mod security;
mod sequence;
mod server;
mod stop;
#[cfg(test)]
#[path = "../tests/support/reason.rs"]
mod test_reason;
mod unread;
mod yaml;

pub use binding::{InputMembers, input_members, unexposed_output_headers};
pub use diagnostic::OpenApiDiagnostic;
use dynamic_openapi_client::graph::DocumentBuilder;
/// What a host names to implement [`Transport`] and to configure a provider, from the one
/// client revision this adapter is built with, so a host depends on this crate alone. A
/// transport companion, such as the client's native or Fetch transport, must come from the
/// same client revision, or its types are not these.
pub use dynamic_openapi_client::{
    Cancellation, Diagnostic, Header, Limits, Outcome, diagnostics,
    graph::{GraphLimits, ResourceInput, ResourceLayout},
    transport,
};
pub use invocation::{
    InvocationFuture, Preflight, PreparedSource, RequestLine, Transport, TransportReport,
};
pub use media::RequestMediaElection;
use openbindings::{JsonValue, WorkControl};
use openbindings_invocation::CancellationToken;
pub use remedy::Remedy;
pub use response::{
    JsonParsePosition, ResponseDiagnostics, ResponseReason, bearer_challenge_has_error,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
pub use stop::{Refusal, RefusalClass};
pub use yaml::check_description_yaml;

/// Experimental native Swagger 2.0 profile.
pub const KIND_20: &str = "local.openapi-2.0.r3";
/// The private kind for OpenAPI 3.1 descriptions: sources whose document's `openapi`
/// is 3.1.x. Defined by this project for its own use; not a published standard.
pub const KIND_31: &str = "local.openapi-3.1.r3";
/// The private kind for OpenAPI 3.0 descriptions: sources whose document's `openapi`
/// is 3.0.x. Defined by this project for its own use; not a published standard.
pub const KIND_30: &str = "local.openapi-3.0.r3";
/// The private kind for OpenAPI 3.2 descriptions: sources whose document's `openapi` is
/// 3.2.x. A final 2xx response with content in a JSON sequence media type, or in
/// `text/event-stream`, that the binding accepts delivers each record or dispatched event
/// as its own output value, as it is received. Defined by this project for its own use; not
/// a published standard.
pub const KIND_32: &str = "local.openapi-3.2.r4";
/// The code of a call that completes unsuccessfully because the final response is a
/// non-2xx that the binding's `failure` does not map. It carries no data; the response's
/// diagnostics go to the host alone, through [`OpenApiDiagnostic`].
pub const CODE_STATUS: &str = "openbindings.openapi.status";
/// The code of a call that completes unsuccessfully because the final response cannot
/// become a value: content in a media or charset the kinds cannot read, malformed JSON, or
/// content where none may be. It carries no data; the response's diagnostics go to the
/// host alone, through [`OpenApiDiagnostic`].
pub const CODE_RESPONSE: &str = "openbindings.openapi.response";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Swagger20,
    OpenApi32,
    OpenApi31,
    OpenApi30,
}
impl Kind {
    const ALL: [Self; 4] = [
        Self::OpenApi31,
        Self::OpenApi30,
        Self::OpenApi32,
        Self::Swagger20,
    ];
    fn draft4_subset(self) -> bool {
        matches!(self, Self::OpenApi30 | Self::Swagger20)
    }
    /// Only the exact current labels; a retired label is as unknown as any other.
    fn from_label(label: &str) -> Option<Self> {
        match label {
            KIND_20 => Some(Self::Swagger20),
            KIND_32 => Some(Self::OpenApi32),
            KIND_31 => Some(Self::OpenApi31),
            KIND_30 => Some(Self::OpenApi30),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Swagger20 => KIND_20,
            Self::OpenApi32 => KIND_32,
            Self::OpenApi31 => KIND_31,
            Self::OpenApi30 => KIND_30,
        }
    }
    fn edition(self) -> dynamic_openapi_client::inspect::Edition {
        match self {
            Self::Swagger20 => dynamic_openapi_client::inspect::Edition::Swagger20,
            Self::OpenApi32 => dynamic_openapi_client::inspect::Edition::OpenApi32,
            Self::OpenApi31 => dynamic_openapi_client::inspect::Edition::OpenApi31,
            Self::OpenApi30 => dynamic_openapi_client::inspect::Edition::OpenApi30,
        }
    }
}

/// Which HTTP loopback origins the host guarantees it reaches directly, using only
/// loopback addresses and no proxy on every hop to those origins, including redirects
/// (OA31-102).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DirectLoopback {
    /// No guarantee. A bearer alternative over `http` is unusable.
    #[default]
    None,
    /// These canonical loopback origins only.
    Origins(BTreeSet<String>),
    /// Every loopback origin (`localhost`, `127.0.0.0/8` and `::1`), on any port.
    Every,
}

/// Fixed resources and finite admission budgets. Changing these requires a new provider.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Options {
    /// Client per-resource, operation and HTTP budgets.
    pub limits: Limits,
    /// Host admission for document JSON, including checked source entries and
    /// pull results. When set, its byte and node limits also apply to each
    /// description. The client's depth and service budgets remain independent.
    /// With `None`, descriptions use `limits` and carriers use the SDK defaults.
    pub document_json_limits: Option<openbindings::JsonLimits>,
    /// Aggregate resource graph budgets.
    pub graph_limits: GraphLimits,
    /// Explicit resource bytes and identities; no automatic acquisition occurs.
    pub resources: Vec<ResourceInput>,
    /// Original bytes the host supplies in place of dereferencing a `location`-only
    /// source (OA31-016). Keys match the source's URI as written, which also serves as the
    /// entry's retrieval base. These bytes are ignored when the source embeds `document`.
    pub location_documents: BTreeMap<String, Arc<[u8]>>,
    /// Maximum encoded source data, including its document text.
    pub source_bytes: usize,
    /// Maximum charged adapter inventory bytes, including retained server, parameter and
    /// response media metadata; a server list shared by several operations is charged once.
    /// It separately bounds graph bytes reindexed to infer protocol reference targets.
    /// It also bounds a pull's encoded additions, separately its encoded report, separately
    /// the schemas a pull copies to judge bindings through authored member maps, and every
    /// context challenge this adapter builds.
    /// This is a logical work budget, not an allocator or process RSS measurement.
    pub result_bytes: usize,
    /// Maximum encoded per-attempt context, admitted whole whenever an invocation reads the
    /// context, secured or not. No retained-arena/RSS guarantee.
    pub context_bytes: usize,
    /// Maximum content bytes kept in a host diagnostic (OA31-134). Zero keeps no bytes.
    pub diagnostic_content_bytes: usize,
    /// Whether a caller's context may name a base URL of its own (`server.baseUrl`), which
    /// replaces the effective servers of any binding. Allowed by default. With `false`, a
    /// context naming one is refused (`caller-base-url-refused`), no challenge offers one,
    /// a server that only one could stand for refuses (`server-needs-base-url`), and a
    /// target whose every effective server names a scheme other than `http` or `https` is
    /// excluded (`server-scheme-excluded`), where by default a call with a base URL of the
    /// caller's own goes there.
    ///
    /// This switch removes the caller's base URL and nothing else: it does not confine
    /// requests to the origins the document declares. A server variable without `enum`
    /// still takes any value context supplies, inserted as written (OA31-089), so in
    /// `https://{tenant}.api.example` the value `evil.test/x` names the host `evil.test`.
    /// A host that passes on context it does not trust restricts destinations in its
    /// transport, as the kinds' security considerations advise ("Context chooses
    /// destinations", section 13).
    pub caller_base_url: bool,
    /// The host's direct-route guarantee for HTTP loopback origins (OA31-102).
    pub direct_loopback: DirectLoopback,
}
impl Options {
    /// Per-resource client limits for reading a description.
    pub fn description_limits(&self) -> Limits {
        let mut limits = self.limits.clone();
        if let Some(json) = self.document_json_limits {
            limits.document_bytes = json.max_bytes;
            limits.nodes = json.max_nodes;
        }
        limits
    }
}
/// The longest numeral of a number an expression can compute, such as `-5e-324`: a sign, `0.`
/// and 324 digits. A binary64's shortest significand has no digit past that place (OA31-050).
const BINARY64_NUMERAL_CHARS: usize = 327;
impl Default for Options {
    fn default() -> Self {
        Self {
            document_json_limits: None,
            limits: Limits {
                number_conversion_chars: BINARY64_NUMERAL_CHARS,
                ..Limits::default()
            },
            graph_limits: GraphLimits::default(),
            resources: vec![],
            location_documents: BTreeMap::new(),
            source_bytes: 16 << 20,
            result_bytes: 8 << 20,
            context_bytes: 64 << 10,
            diagnostic_content_bytes: 1024,
            caller_base_url: true,
            direct_loopback: DirectLoopback::default(),
        }
    }
}

/// The kind named by a JSON description's version marker: [`KIND_32`] for
/// `3.2.x`, [`KIND_31`] for `3.1.x`, [`KIND_30`] for `3.0.x`, or [`KIND_20`] for Swagger 2.0. `None` for any other version,
/// a missing, ambiguous or malformed marker, and text that is not one JSON object.
/// A 3.x version is three dot-separated
/// decimal numbers without leading zeros, as the client reads it.
pub fn kind_for(document: &str) -> Option<&'static str> {
    let document = JsonValue::parse(document).ok()?;
    kind_for_value(document.view())
}

/// Recognize the edition of JSON the host has already admitted.
pub fn kind_for_value(document: openbindings::JsonRef<'_>) -> Option<&'static str> {
    if let Some(version) = document.get("swagger") {
        return (document.get("openapi").is_none() && version.as_str().as_deref() == Some("2.0"))
            .then_some(KIND_20);
    }
    let version = document.get("openapi")?.as_str()?;
    let parts: Vec<&str> = version.split('.').collect();
    let numeric = |part: &&str| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && !(part.len() > 1 && part.starts_with('0'))
    };
    match parts.as_slice() {
        ["3", "2", patch] if numeric(patch) => Some(KIND_32),
        ["3", "1", patch] if numeric(patch) => Some(KIND_31),
        ["3", "0", patch] if numeric(patch) => Some(KIND_30),
        _ => None,
    }
}

/// Configuration/source admission category. Messages never include source values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Invalid carrier or malformed supplied data.
    InvalidInput,
    /// A different kind or an unimplemented source/profile.
    Unsupported,
    /// The available resources cannot establish the source.
    Unreadable,
    /// A configured budget was exhausted.
    Limit,
    /// Cooperative cancellation.
    Cancelled,
}
/// Safe adapter admission error, the native error of description, source checking and
/// pull. Interface failures map it into their own vocabulary.
#[derive(Clone, Debug)]
pub struct Error {
    refusal_class: Option<RefusalClass>,
    kind: ErrorKind,
    code: &'static str,
    message: Option<Message>,
    remedy: Option<Box<Remedy>>,
}
impl Error {
    /// Typed admission category.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    /// Stable implementation diagnostic, not a binding-spec requirement.
    pub fn code(&self) -> &'static str {
        self.code
    }
    /// The class a refusal with this cause has (OA31-135), when known.
    pub fn class(&self) -> Option<RefusalClass> {
        self.refusal_class
    }
    /// The setting that stopped admission, when the budget is known.
    pub fn limit(&self) -> Option<&str> {
        self.setting()
    }
    fn setting(&self) -> Option<&'static str> {
        self.remedy()?.limit_setting()
    }
    /// The next action, when admission was denied.
    pub fn remedy(&self) -> Option<&Remedy> {
        self.remedy.as_deref()
    }
    pub(crate) fn new(kind: ErrorKind, code: &'static str, remedy: Remedy) -> Self {
        Self {
            kind,
            code,
            refusal_class: reason::of(code).class,
            message: None,
            remedy: Some(Box::new(remedy)),
        }
    }
    /// What was built passed `Options::result_bytes`.
    pub(crate) fn over_results(code: &'static str) -> Self {
        let remedy = Remedy::implementation_limit("result_bytes");
        Self::new(ErrorKind::Limit, code, remedy)
    }
    pub(crate) fn cancelled() -> Self {
        Self {
            kind: ErrorKind::Cancelled,
            code: "cancelled",
            refusal_class: None,
            message: None,
            remedy: None,
        }
    }
    pub(crate) fn with_message(mut self, cause: Message) -> Self {
        self.message = Some(cause);
        self
    }
    pub(crate) fn limited(
        code: &'static str,
        setting: &'static str,
        work: &'static str,
        maximum: usize,
        actual: usize,
    ) -> Self {
        Self::new(
            ErrorKind::Limit,
            code,
            Remedy::implementation_limit(setting),
        )
        .with_message(message!(
            "The {} requires at least {}{}, exceeding {} (maximum {}).",
            Message::from(work),
            actual,
            Message::from(match setting {
                "limits.descriptor_work" => " units of descriptor work",
                "limits.schema_fact_work" => " units of schema fact work",
                "limits.schema_fact_depth" | "limits.depth" => " levels of nesting",
                "limits.nodes" | "graph_limits.nodes" => " nodes",
                "graph_limits.resources" => " resources",
                "graph_limits.identities" => " resource identities",
                "graph_limits.reference_edges" => " reference edges",
                "graph_limits.layout_roots" => " layout roots",
                "limits.reference_steps" => " reference steps",
                "limits.document_bytes"
                | "graph_limits.original_bytes"
                | "graph_limits.retained_bytes"
                | "graph_limits.metadata_bytes"
                    if work == "description analysis" =>
                {
                    " bytes"
                }
                _ => "",
            }),
            Message::from(setting),
            maximum
        ))
    }
    /// What a call refuses, and a source check rejects, when its source is denied: what is
    /// wrong with the source data, the rule and what to change; or, for a source within the
    /// kind, what this implementation does not support. A cancellation refuses nothing.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        let remedy = self.remedy()?.clone();
        let cause = self.message.clone().unwrap_or_else(|| {
            let otherwise = match self.kind {
                ErrorKind::Unsupported => {
                    "The source is within the kind, but this implementation does not support it."
                }
                ErrorKind::Limit => "A budget stopped description analysis.",
                _ => "The source data is not valid under this kind.",
            };
            reason::of(self.code).said.unwrap_or(otherwise).into()
        });
        let mut refusal = Refusal::new(self.code, cause, remedy);
        refusal.class = self.refusal_class;
        Some(refusal)
    }
    /// The namespaced code reports and rejections carry.
    pub(crate) fn qualified(&self) -> String {
        qualified(self.code)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OpenAPI adapter admission: {}", self.code)?;
        if self.kind != ErrorKind::Cancelled {
            write!(
                f,
                ": {}",
                self.refusal().expect("a denied source").sentence()
            )?;
        }
        Ok(())
    }
}
impl std::error::Error for Error {}
/// This implementation's namespaced form of a diagnostic code.
fn qualified(code: &str) -> String {
    format!("openbindings.openapi.{code}")
}

mod sealed {
    /// What a provider's transport slot can do: `()` holds no transport, and every
    /// [`crate::Transport`] can invoke.
    pub trait Slot {
        /// Whether the provider can invoke bindings.
        const INVOKES: bool;
    }
}
impl sealed::Slot for () {
    const INVOKES: bool = false;
}
impl<T: Transport> sealed::Slot for T {
    const INVOKES: bool = true;
}

/// Reusable adapter: one source's analysis and, once bound, one transport. Description,
/// source checking and pull need no transport; bind one with [`Self::with_transport`] to
/// invoke bindings, or take another provider bound to another transport with
/// [`Self::share`], which shares this one's options and analysis.
///
/// One immutable prepared source is cached, shared by every provider [`Self::share`]
/// makes. A call, check or pull of another source replaces it, so a host serving several
/// sources keeps one provider for each and owns that map and its eviction. Each use compares
/// the source's data with the cached one's; [`Self::prepare_source`] reads a source once for
/// a host that judges many of its bindings. No mutex is held during source analysis or host
/// I/O. Concurrent misses may compute duplicate results; the last completed analysis
/// replaces the single cache entry. Supplied resources must be reconstructed for an
/// independent cold reload.
pub struct OpenApi<T = ()> {
    options: Arc<Options>,
    transport: T,
    cached: Arc<Mutex<Option<Arc<analysis::Prepared>>>>,
    #[cfg(test)]
    preparations: Arc<std::sync::atomic::AtomicUsize>,
    /// Schema comparisons pulls have made.
    #[cfg(test)]
    comparisons: Arc<std::sync::atomic::AtomicUsize>,
    /// Targets pulls have projected.
    #[cfg(test)]
    projections: Arc<std::sync::atomic::AtomicUsize>,
}
impl Default for OpenApi<()> {
    fn default() -> Self {
        Self {
            options: Arc::new(Options::default()),
            transport: (),
            cached: Arc::default(),
            #[cfg(test)]
            preparations: Arc::default(),
            #[cfg(test)]
            comparisons: Arc::default(),
            #[cfg(test)]
            projections: Arc::default(),
        }
    }
}
impl OpenApi<()> {
    /// Check a fixed supplied-resource collection without performing I/O.
    pub fn new(options: Options) -> Result<Self, Error> {
        let mut builder =
            DocumentBuilder::new(options.description_limits(), options.graph_limits.clone());
        for (index, resource) in options.resources.iter().enumerate() {
            builder.add(resource.clone()).map_err(|diagnostic| {
                analysis::resource_admission(&diagnostic, index, ErrorKind::InvalidInput)
            })?;
        }
        Ok(Self {
            options: Arc::new(options),
            ..Self::default()
        })
    }
}
impl<T> OpenApi<T> {
    /// Bind application-owned HTTP execution. Native and local non-Send hosts are supported.
    ///
    /// `transport` must present no TLS client certificate to a service whose description offers a
    /// `mutualTLS` login. The adapter cannot see one, counts none as held (OA31-100), and would
    /// call under another login or none where the kind asks which login is meant.
    pub fn with_transport<H: Transport>(self, transport: H) -> OpenApi<H> {
        OpenApi {
            options: self.options,
            transport,
            cached: self.cached,
            #[cfg(test)]
            preparations: self.preparations,
            #[cfg(test)]
            comparisons: self.comparisons,
            #[cfg(test)]
            projections: self.projections,
        }
    }
    /// Another provider bound to `transport`, sharing this one's options and its cached
    /// analysis: a source analyzed through either is not analyzed again through the other.
    /// Making one costs two reference counts, so a host can bind a transport per tenant,
    /// per deadline or per call, such as one that records what each request of one call
    /// showed. Either provider may be dropped first.
    pub fn share<H: Transport>(&self, transport: H) -> OpenApi<H> {
        OpenApi {
            options: self.options.clone(),
            transport,
            cached: self.cached.clone(),
            #[cfg(test)]
            preparations: self.preparations.clone(),
            #[cfg(test)]
            comparisons: self.comparisons.clone(),
            #[cfg(test)]
            projections: self.projections.clone(),
        }
    }
    /// The analysis of one source, given its kind label and optional data.
    fn prepare(
        &self,
        kind: &str,
        data: Option<&JsonValue>,
        control: &CancellationToken,
    ) -> Result<Arc<analysis::Prepared>, Error> {
        self.prepare_scope(kind, data, None, control)
    }
    fn prepare_scope(
        &self,
        kind: &str,
        data: Option<&JsonValue>,
        target: Option<(&str, &str, bool)>,
        control: &CancellationToken,
    ) -> Result<Arc<analysis::Prepared>, Error> {
        self.prepare_with(
            kind,
            data,
            target,
            control,
            |kind, data, cancellation, graph| {
                let graph = match graph {
                    Some(graph) => graph,
                    None => analysis::admit(kind, data, &self.options, control, cancellation)?,
                };
                analysis::prepare_operations(graph, target, &self.options, control, cancellation)
            },
        )
    }
    /// The cached analysis of a source, or a new one from `analyze`, which receives a
    /// client cancellation that follows `control` for the client's own stages.
    fn prepare_with(
        &self,
        kind: &str,
        data: Option<&JsonValue>,
        target: Option<(&str, &str, bool)>,
        control: &CancellationToken,
        analyze: impl FnOnce(
            Kind,
            &JsonValue,
            &dynamic_openapi_client::Cancellation,
            Option<Arc<analysis::SourceGraph>>,
        ) -> Result<analysis::Prepared, Error>,
    ) -> Result<Arc<analysis::Prepared>, Error> {
        check(control)?;
        let kind = Kind::from_label(kind).ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                "unsupported-kind",
                crate::Remedy::implementation("the requested kind"),
            )
        })?;
        let data = data.ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "missing-source-data",
                crate::Remedy::source_data(""),
            )
        })?;
        if data.bytes().len() > self.options.source_bytes {
            return Err(Error::limited(
                "source-limit",
                "source_bytes",
                "source data in bytes",
                self.options.source_bytes,
                data.bytes().len(),
            ));
        }
        let (graph, evicted) = {
            let mut cache = self.cached.lock().map_err(|_| {
                Error::new(
                    ErrorKind::Unreadable,
                    "poisoned-cache",
                    crate::Remedy::implementation("source preparation").stated(),
                )
            })?;
            check(control)?;
            let same = cache
                .as_ref()
                .filter(|p| p.kind == kind && p.source_text.as_ref() == data.text());
            if let Some(prepared) = same
                && (!prepared.target_only
                    || target.is_some_and(|(path, method, additional)| {
                        prepared.selected_unit(path, method, additional).is_some()
                    }))
            {
                return Ok(prepared.clone());
            }
            match same {
                Some(prepared) => (Some(prepared.graph.clone()), None),
                None => (None, cache.take()),
            }
        };
        // Drop the old graph and analyze the new source without the cache mutex.
        drop(evicted);
        let (cancellation, relay) = relay(control);
        let reused = graph.is_some();
        let prepared = Arc::new(analyze(kind, data, &cancellation, graph)?);
        drop(relay);
        #[cfg(test)]
        self.preparations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut cache = self.cached.lock().map_err(|_| {
            Error::new(
                ErrorKind::Unreadable,
                "poisoned-cache",
                crate::Remedy::implementation("source preparation").stated(),
            )
        })?;
        check(control)?;
        // A target switch can finish after a full inventory or a source change.
        // Publish it only while its graph is current and still needs a target.
        if reused
            && !cache
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(&p.graph, &prepared.graph))
        {
            return Ok(prepared);
        }
        if let Some(full) = cache.as_ref()
            && !full.target_only
            && (reused || (full.kind == kind && full.source_text.as_ref() == data.text()))
        {
            return Ok(full.clone());
        }
        *cache = Some(prepared.clone());
        Ok(prepared)
    }
}
/// A client cancellation that follows the caller's: cancelling `control`, from any thread,
/// cancels it at once, so the client's own checkpoints inside parsing, graph building and
/// operation description observe it, not only the adapter's checks between them. The link
/// holds until the returned registration is dropped, and runs only from caller to client.
fn relay(
    control: &CancellationToken,
) -> (
    dynamic_openapi_client::Cancellation,
    openbindings_invocation::Cancellation,
) {
    struct Cancel(dynamic_openapi_client::Cancellation);
    impl std::task::Wake for Cancel {
        fn wake(self: Arc<Self>) {
            self.0.cancel();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.cancel();
        }
    }
    let client = dynamic_openapi_client::Cancellation::default();
    let waker = std::task::Waker::from(Arc::new(Cancel(client.clone())));
    let mut registration = control.cancelled();
    if std::future::Future::poll(
        std::pin::Pin::new(&mut registration),
        &mut std::task::Context::from_waker(&waker),
    )
    .is_ready()
    {
        client.cancel();
    }
    (client, registration)
}
fn check(control: &dyn WorkControl) -> Result<(), Error> {
    if control.is_cancelled() {
        Err(Error::cancelled())
    } else {
        Ok(())
    }
}
fn json(value: &serde_json_compat::Value) -> Result<JsonValue, Error> {
    JsonValue::parse(value.to_string()).map_err(|_| Error::over_results("result-limit"))
}

/// Limits for reparsing JSON whose bounds were already checked.
pub(crate) fn admitted_json_limits() -> openbindings::JsonLimits {
    let mut limits = openbindings::JsonLimits::default();
    limits.max_bytes = usize::MAX;
    limits.max_depth = usize::MAX;
    limits.max_nodes = u32::MAX as usize;
    limits
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use openbindings_invocation::CancellationToken;
    use std::sync::atomic::Ordering;
    fn data(uri: &str) -> JsonValue {
        json(&serde_json_compat::json!({"document":include_str!("../tests/fixtures/parcels/parcels.json"),"location":uri})).unwrap()
    }
    fn prepare(
        provider: &OpenApi,
        data: &JsonValue,
        control: &CancellationToken,
    ) -> Result<Arc<analysis::Prepared>, Error> {
        provider.prepare(KIND_31, Some(data), control)
    }
    #[test]
    fn one_source_cache_checks_content_base_and_fixed_options() {
        let provider = OpenApi::default();
        let control = CancellationToken::new();
        let a = data("https://a.invalid/doc.json");
        let first = prepare(&provider, &a, &control).unwrap();
        let same = prepare(&provider, &a.clone(), &control).unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        let equivalent = data("https://a.invalid/doc.json");
        assert!(Arc::ptr_eq(
            &first,
            &prepare(&provider, &equivalent, &control).unwrap()
        ));
        assert_eq!(provider.preparations.load(Ordering::Relaxed), 1);
        let b = data("https://b.invalid/doc.json");
        assert!(!Arc::ptr_eq(
            &first,
            &prepare(&provider, &b, &control).unwrap()
        ));
        assert_eq!(provider.preparations.load(Ordering::Relaxed), 2);
        drop(same);
        drop(first);
        let weak = Arc::downgrade(provider.cached.lock().unwrap().as_ref().unwrap());
        prepare(&provider, &a, &control).unwrap();
        assert!(weak.upgrade().is_none());
        let options = Options {
            source_bytes: 0,
            ..Default::default()
        };
        assert!(prepare(&OpenApi::new(options).unwrap(), &a, &control).is_err());
    }

    #[test]
    fn preparing_a_bound_target_reuses_the_graph_and_leaves_inventory_to_pull() {
        let provider = OpenApi::default();
        let control = CancellationToken::new();
        let value = json(&serde_json_compat::json!({"document":{"openapi":"3.1.0",
            "info":{"title":"Inventory","version":"1"},
            "paths":{"/a":{"get":{"responses":{"204":{"description":"ok"}}}},
                     "/b":{"post":{"responses":{"204":{"description":"ok"}}}}}}}))
        .unwrap();
        let one = |path, method| {
            provider
                .prepare_scope(KIND_31, Some(&value), Some((path, method, false)), &control)
                .unwrap()
        };
        let a = one("/a", "get");
        assert_eq!(a.units.len(), 1);
        let b = one("/b", "post");
        assert_eq!(b.units.len(), 1);
        assert!(Arc::ptr_eq(&a.graph, &b.graph));
        assert!(Arc::ptr_eq(&b, &one("/b", "post")));
        let all = prepare(&provider, &value, &control).unwrap();
        assert!(Arc::ptr_eq(&all.graph, &a.graph));
        assert_eq!(all.units.len(), 2);
        assert!(Arc::ptr_eq(&all, &one("/a", "get")));
    }

    #[test]
    fn a_target_switch_preserves_the_graph_on_failure_and_concurrent_promotion() {
        for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
            let provider = OpenApi::default();
            let value = json(&serde_json_compat::json!({"document":{"openapi":version,
                "info":{"title":"Inventory","version":"1"},
                "paths":{"/a":{"get":{"responses":{"204":{"description":"ok"}}}},
                         "/b":{"get":{"responses":{"204":{"description":"ok"}}}}}}}))
            .unwrap();
            let control = CancellationToken::new();
            let first = provider
                .prepare_scope(kind, Some(&value), Some(("/a", "get", false)), &control)
                .unwrap();
            let target = Some(("/b", "get", false));
            let error = provider
                .prepare_with(kind, Some(&value), target, &control, |_, _, _, graph| {
                    assert!(Arc::ptr_eq(&first.graph, &graph.unwrap()));
                    Err(Error::cancelled())
                })
                .err()
                .unwrap();
            assert_eq!(error.kind(), ErrorKind::Cancelled);
            let again = provider
                .prepare_scope(kind, Some(&value), Some(("/a", "get", false)), &control)
                .unwrap();
            assert!(Arc::ptr_eq(&first, &again));

            // Finish a pull inside the target miss, before the late target publishes.
            provider
                .prepare_with(
                    kind,
                    Some(&value),
                    target,
                    &control,
                    |_, _, cancellation, graph| {
                        let full = provider.prepare(kind, Some(&value), &control)?;
                        assert!(Arc::ptr_eq(&full.graph, &first.graph));
                        analysis::prepare_operations(
                            graph.unwrap(),
                            target,
                            &provider.options,
                            &control,
                            cancellation,
                        )
                    },
                )
                .unwrap();
            let cached = provider.cached.lock().unwrap();
            let full = cached.as_ref().unwrap();
            assert!(!full.target_only);
            assert!(Arc::ptr_eq(&full.graph, &first.graph));
        }
    }

    #[test]
    fn a_shared_provider_uses_the_analysis_of_the_one_it_shares() {
        use dynamic_openapi_client::transport::PreparedRequest;
        let unbound = OpenApi::default();
        let control = CancellationToken::new();
        let a = data("https://a.invalid/doc.json");
        let first = prepare(&unbound, &a, &control).unwrap();
        // Two transports over the one analysis, either way round, and neither analyzes.
        let transport = |_: PreparedRequest, _: dynamic_openapi_client::Cancellation| async {
            Outcome::not_dispatched(diagnostics::HostRefusal::Unavailable.into(), false, None)
        };
        let one = unbound.share(transport);
        let two = one.share(transport);
        for provider in [&one, &two] {
            let same = provider.prepare(KIND_31, Some(&a), &control).unwrap();
            assert!(Arc::ptr_eq(&first, &same));
        }
        assert_eq!(unbound.preparations.load(Ordering::Relaxed), 1);
        // Another source through one of them replaces the entry they all share.
        let b = data("https://b.invalid/doc.json");
        let other = two.prepare(KIND_31, Some(&b), &control).unwrap();
        drop(two);
        assert!(Arc::ptr_eq(
            &other,
            unbound.cached.lock().unwrap().as_ref().unwrap()
        ));
        assert_eq!(one.preparations.load(Ordering::Relaxed), 2);
        assert!(Arc::ptr_eq(&one.options, &unbound.options));
    }

    #[test]
    fn a_prepared_source_judges_its_own_bindings_without_reading_again() {
        let provider = OpenApi::default();
        let control = CancellationToken::new();
        let data = |location: &str| {
            serde_json_compat::from_str::<serde_json_compat::Value>(&data(location).text()).unwrap()
        };
        let binding = |source: &str, path: &str| {
            serde_json_compat::json!({"operation":"health","source":source,
                "data":{"path":path,"method":"get","input":{}}})
        };
        let document = openbindings::Document::parse(
            serde_json_compat::json!({"openbindings":"0.2.0","operations":{"health":{}},
                "sources":{
                    "a":{"kind":KIND_31,"data":data("https://a.invalid/doc.json")},
                    "b":{"kind":KIND_31,"data":data("https://b.invalid/doc.json")},
                    "broken":{"kind":KIND_31,"data":{"document":"{"}}},
                "bindings":{"a":binding("a", "/health"),"b":binding("b", "/health"),
                    "absent":binding("a", "/absent"),"broken":binding("broken", "/health")}})
            .to_string(),
        )
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
        let [a, b, broken] = ["a", "b", "broken"]
            .map(|key| provider.prepare_source(document.source(key).unwrap(), &control));
        // A preflight that compared its source with the cached one would fill this again.
        *provider.cached.lock().unwrap() = None;
        for _ in 0..2 {
            for (source, key) in [(&a, "a"), (&b, "b")] {
                assert!(source.error().is_none());
                assert!(matches!(
                    source.preflight_details(key, &control),
                    Ok(Preflight::Ready)
                ));
            }
        }
        assert_eq!(provider.preparations.load(Ordering::Relaxed), 2);
        assert!(provider.cached.lock().unwrap().is_none());
        for (source, key, code) in [
            (&a, "absent", "target-absent"),
            (&broken, "broken", broken.error().unwrap().code()),
        ] {
            let Ok(Preflight::Refused(refusal)) = source.preflight_details(key, &control) else {
                panic!("{key} is refused")
            };
            assert_eq!(refusal.code(), code);
        }
        let other = a.preflight_details("b", &control).unwrap_err();
        assert_eq!(
            other.code(),
            openbindings_invocation::InvocationError::binding_not_found().code()
        );
    }

    #[test]
    fn a_source_too_large_to_read_in_full_refuses_every_prepared_binding() {
        let paths: serde_json_compat::Map<_, _> = (0..80)
            .map(|at| {
                let target = serde_json_compat::json!({"get":{"operationId":format!("read{at}"),
                    "responses":{"204":{"description":"Done"}}}});
                (format!("/p{at}"), target)
            })
            .collect();
        let document = openbindings::Document::parse(
            serde_json_compat::json!({"openbindings":"0.2.0","operations":{"read":{}},
                "sources":{"api":{"kind":KIND_31,"data":{"document":{"openapi":"3.1.1",
                    "info":{"title":"Many","version":"1"},
                    "servers":[{"url":"https://api.invalid"}],"paths":paths}}}},
                "bindings":{"read":{"operation":"read","source":"api",
                    "data":{"path":"/p0","method":"get","input":{}}}}})
            .to_string(),
        )
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
        let provider = OpenApi::new(Options {
            result_bytes: 4096,
            ..Options::default()
        })
        .unwrap();
        let control = CancellationToken::new();
        let request = openbindings_invocation::BindingRequest::new(document.clone(), "read");
        assert!(matches!(
            provider.preflight_details(&request, &control),
            Ok(Preflight::Ready)
        ));
        let source = provider.prepare_source(document.source("api").unwrap(), &control);
        let Ok(Preflight::Refused(refusal)) = source.preflight_details("read", &control) else {
            panic!("the whole source is past the limit")
        };
        assert_eq!(refusal.code(), "result-limit");
        assert_eq!(source.error().unwrap().code(), "result-limit");
    }

    #[test]
    fn a_document_names_its_kind_by_its_openapi_version() {
        for (document, kind) in [
            (r#"{"openapi":"3.1.2"}"#, Some(KIND_31)),
            (r#"{"openapi":"3.1.0","info":{}}"#, Some(KIND_31)),
            (r#"{"openapi":"3.0.4"}"#, Some(KIND_30)),
            (r#"{"openapi":"3.0.10"}"#, Some(KIND_30)),
            (r#"{"openapi":"3.2.0"}"#, Some(KIND_32)),
            (r#"{"openapi":"3.1"}"#, None),
            (r#"{"openapi":"3.01.0"}"#, None),
            (r#"{"openapi":"3.1.02"}"#, None),
            (r#"{"openapi":"3.1.x"}"#, None),
            (r#"{"openapi":3.1}"#, None),
            (r#"{"swagger":"2.0"}"#, Some(KIND_20)),
            (r#"{"swagger":2.0}"#, None),
            (r#"{"swagger":"2.0.0"}"#, None),
            (r#"{"swagger":"2.0","openapi":"3.1.0"}"#, None),
            (r#"{"info":{}}"#, None),
            ("openapi: 3.1.0\n", None),
            ("[]", None),
        ] {
            assert_eq!(kind_for(document), kind, "{document}");
        }
    }

    #[test]
    fn the_cache_retains_the_source_data_alone() {
        use openbindings_kind_description::{CheckSourceRequest, Context, SourceChecker};
        let provider = OpenApi::default();
        let source = data("https://a.invalid/doc.json");
        // A source check request carries its data and its context in one value.
        let secret = "context-only-credential-0123456789";
        let context = Context::try_from(
            json(&serde_json_compat::json!({"credentials": {"Token": secret}})).unwrap(),
        )
        .unwrap();
        let request =
            CheckSourceRequest::new(KIND_31, Some(source.clone()), Some(context)).unwrap();
        assert!(
            provider
                .handle_check_source(request, CancellationToken::new())
                .into_inner()
                .is_ok()
        );
        let cached = provider.cached.lock().unwrap().clone().unwrap();
        // Once the request is gone, the cache holds the source data's text and nothing else.
        let retained = cached.source_text.as_bytes();
        assert!(
            !String::from_utf8_lossy(retained).contains(secret),
            "the cache retains the request's context"
        );
        assert!(retained == source.text().as_bytes());
        // A pull's source data is part of the whole document; that is not retained either.
        let document = format!(
            r#"{{"openbindings":"0.2.0","operations":{{}},"x-unrelated":"{}","sources":{{"api":{{"kind":"{KIND_31}","data":{}}}}}}}"#,
            "u".repeat(4096),
            data("https://b.invalid/doc.json").text()
        );
        let document = openbindings::Document::parse(&document)
            .unwrap()
            .validate()
            .unwrap()
            .conformant()
            .unwrap();
        let request = openbindings_source_pull::PullRequest::new(document, "api");
        assert!(
            openbindings_source_pull::SourcePuller::handle_pull_source(
                &provider,
                request,
                CancellationToken::new()
            )
            .into_inner()
            .is_ok()
        );
        let cached = provider.cached.lock().unwrap().clone().unwrap();
        assert!(
            cached.source_text.as_ref() == data("https://b.invalid/doc.json").text(),
            "the cache retains the whole document"
        );
    }

    #[test]
    fn different_documents_analyze_concurrently_without_the_cache_lock() {
        let provider = OpenApi::default();
        let sources = [
            data("https://a.invalid/doc.json"),
            json(&serde_json_compat::json!({
                "document": include_str!("../tests/fixtures/parcels/destinations.json")
            }))
            .unwrap(),
        ];
        let analyzing = std::sync::Barrier::new(2);
        let (started, entered) = std::sync::mpsc::channel();
        let analyze = |data: &JsonValue, started: Option<std::sync::mpsc::Sender<()>>| {
            let control = CancellationToken::new();
            provider
                .prepare_with(
                    KIND_31,
                    Some(data),
                    None,
                    &control,
                    |kind, data, cancellation, _| {
                        // No other thread can be in cache lookup at this checkpoint.
                        // Fail before the barrier if analysis holds the mutex.
                        assert!(provider.cached.try_lock().is_ok());
                        if let Some(started) = started {
                            started.send(()).unwrap();
                        }
                        // Neither analysis can finish until both have entered.
                        analyzing.wait();
                        analysis::prepare(kind, data, &provider.options, &control, cancellation)
                    },
                )
                .unwrap()
        };
        let prepared = std::thread::scope(|scope| {
            let analyze = &analyze;
            let first_source = &sources[0];
            let first = scope.spawn(move || analyze(first_source, Some(started)));
            // Start the second lookup only after the first analysis is waiting.
            entered.recv().unwrap();
            let second = scope.spawn(|| analyze(&sources[1], None));
            vec![first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(provider.preparations.load(Ordering::Relaxed), 2);
        for (data, prepared) in sources.iter().zip(&prepared) {
            let expected = analysis::prepare(
                Kind::OpenApi31,
                data,
                &provider.options,
                &CancellationToken::new(),
                &dynamic_openapi_client::Cancellation::default(),
            )
            .unwrap();
            assert_eq!(prepared.summary(), expected.summary());
        }
        let weak: Vec<_> = prepared.iter().map(Arc::downgrade).collect();
        drop(prepared);
        // Exactly one result is retained, whichever computation completed last.
        assert_eq!(weak.iter().filter(|p| p.upgrade().is_some()).count(), 1);
    }

    #[test]
    fn cancellation_reaches_the_clients_own_analysis_stages() {
        let provider = OpenApi::default();
        let control = CancellationToken::new();
        // Only the client's parse can reject this entry: a rejection would show that the
        // parse ran after the caller had cancelled.
        let malformed = json(&serde_json_compat::json!({"document": "{"})).unwrap();
        let error = provider
            .prepare_with(
                KIND_31,
                Some(&malformed),
                None,
                &control,
                |kind, data, cancellation, _| {
                    // The caller cancels once the adapter's own checks have passed.
                    control.cancel();
                    analysis::prepare(kind, data, &provider.options, &control, cancellation)
                },
            )
            .err()
            .unwrap();
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::Cancelled, "cancelled")
        );
    }

    #[test]
    fn failed_analysis_evicts_previous_entry_and_preserves_result_budget() {
        let provider = OpenApi::default();
        let control = CancellationToken::new();
        let valid = data("https://a.invalid/doc.json");
        let weak = Arc::downgrade(&prepare(&provider, &valid, &control).unwrap());
        let malformed = json(&serde_json_compat::json!({"document": "{"})).unwrap();
        assert!(prepare(&provider, &malformed, &control).is_err());
        assert!(weak.upgrade().is_none());
        assert!(provider.cached.lock().unwrap().is_none());

        let bounded = OpenApi::new(Options {
            result_bytes: 1,
            ..Default::default()
        })
        .unwrap();
        let error = prepare(&bounded, &valid, &control).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::Limit);
        assert_eq!(error.code(), "result-limit");
        assert!(bounded.cached.lock().unwrap().is_none());
    }
}
