//! The action a host can take after an OpenAPI refusal.
use crate::Message;
use std::borrow::Cow;

/// A machine-readable next step. Targets are JSON Pointers, resource URIs, setting
/// names, or the names of features or response fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Remedy {
    kind: Kind,
    target: Cow<'static, str>,
    stated: bool,
    shortened: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Description,
    SourceData,
    Resource,
    BindingData,
    ObiDocument,
    Context,
    Input,
    /// An input value that is missing, not wrong.
    MissingInput,
    /// The operation may rule out changing this input to match the binding.
    EncodedQueryInput,
    RuledLimit,
    ImplementationLimit,
    Implementation,
    Service,
    Retry,
}

macro_rules! remedies {
    ($($name:ident: $kind:ident),+ $(,)?) => {
        $(pub(crate) fn $name(target: impl Into<Cow<'static, str>>) -> Self {
            Self { kind: Kind::$kind, target: target.into(), stated: false, shortened: false }
        })+
    };
}

impl Remedy {
    remedies! {
        source_data: SourceData,
        binding_data: BindingData,
        obi_document: ObiDocument,
        context: Context,
        input: Input,
        ruled_limit: RuledLimit,
        implementation_limit: ImplementationLimit,
        implementation: Implementation,
        service: Service,
        retry: Retry,
    }

    /// The pointer names no URI with its userinfo. Nothing looks a value up by it.
    pub(crate) fn description(pointer: impl Into<Cow<'static, str>>) -> Self {
        let mut target = pointer.into();
        if let Cow::Owned(shown) = crate::needs::display_pointer(&target) {
            target = Cow::Owned(shown);
        }
        Self {
            kind: Kind::Description,
            target,
            stated: false,
            shortened: false,
        }
    }

    pub(crate) fn resource(uri: impl AsRef<str>) -> Self {
        Self {
            kind: Kind::Resource,
            target: Cow::Owned(crate::needs::without_userinfo(uri.as_ref())),
            stated: false,
            shortened: false,
        }
    }

    /// The kind of action, as used in structured report details.
    pub fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Description => "description",
            Kind::SourceData => "sourceData",
            Kind::Resource => "resource",
            Kind::BindingData => "bindingData",
            Kind::ObiDocument => "obiDocument",
            Kind::Context => "context",
            Kind::Input | Kind::MissingInput | Kind::EncodedQueryInput => "input",
            Kind::RuledLimit => "ruledLimit",
            Kind::ImplementationLimit => "implementationLimit",
            Kind::Implementation => "implementation",
            Kind::Service => "service",
            Kind::Retry => "retry",
        }
    }

    /// Borrowed feature labels and rule numbers are fixed in the adapter. Appending a member
    /// or deriving a target from the request instead gives an owned string.
    pub(crate) fn fixed_label(&self) -> bool {
        matches!(
            (self.kind, &self.target),
            (Kind::Implementation | Kind::RuledLimit, Cow::Borrowed(_))
        )
    }

    pub(crate) fn mask_target(&mut self, sensitive: impl Fn(&str) -> bool) {
        while !self.target.is_empty() && sensitive(&self.target) {
            self.shortened = true;
            // Keep the closest addressable ancestor that does not identify the credential.
            let Some((parent, _)) = self.target.rsplit_once('/') else {
                self.target = Cow::Borrowed("");
                break;
            };
            self.target = Cow::Owned(parent.to_owned());
        }
    }

    /// Whether masking a sensitive value shortened the target to an
    /// ancestor. A shortened pointer locates a containing value only.
    /// Do not replace the value at that pointer to repair a member.
    /// Display-only URI redaction does not change a context pointer.
    pub fn target_was_shortened(&self) -> bool {
        self.shortened
    }

    /// The member, resource, setting, or feature to act on. A context
    /// pointer is exact unless [Self::target_was_shortened] is true.
    /// Its scheme name can be a URI with userinfo (OA32-022), so show
    /// the message to a person instead of displaying the raw pointer.
    pub fn target(&self) -> &str {
        &self.target
    }

    pub(crate) fn member(mut self, pointer_token: &str) -> Self {
        self.target.to_mut().push('/');
        self.target.to_mut().push_str(pointer_token);
        self
    }

    /// Keep more specific wording already in the message.
    pub(crate) fn stated(mut self) -> Self {
        self.stated = true;
        self
    }

    /// The input gives no value here, so there is none to correct.
    pub(crate) fn missing(mut self) -> Self {
        if self.kind == Kind::Input {
            self.kind = Kind::MissingInput;
        }
        self
    }

    /// A constant keeps its binding pointer and the usual binding correction.
    pub(crate) fn encoded_query(mut self) -> Self {
        if self.kind == Kind::Input {
            self.kind = Kind::EncodedQueryInput;
        }
        self
    }

    pub(crate) fn limit_setting(&self) -> Option<&'static str> {
        match (self.kind, &self.target) {
            (Kind::ImplementationLimit, Cow::Borrowed(setting)) => Some(*setting),
            _ => None,
        }
    }

    pub(crate) fn is_stated(&self) -> bool {
        self.stated
    }

    pub(crate) fn render(&self, mut cause: Message) -> Message {
        if self.stated {
            return cause;
        }
        if self
            .limit_setting()
            .is_some_and(|setting| setting.starts_with("limits.form_"))
        {
            return cause.fixed(" Send fewer or smaller form members.");
        }
        let (prefix, suffix) = match self.kind {
            Kind::Description => ("Correct the description at ", "."),
            Kind::SourceData => ("Correct source data at ", "."),
            Kind::Resource => ("Supply the resource at ", "."),
            Kind::BindingData => ("Correct binding data at ", "."),
            Kind::ObiDocument => ("Correct the OBI document at ", "."),
            Kind::Context => ("Set context at ", "."),
            Kind::Input => ("Correct the invocation input at ", "."),
            Kind::EncodedQueryInput => (
                "Check ",
                ". If no encoding fits the operation, review the binding.",
            ),
            Kind::MissingInput => ("Give it a value in the invocation input at ", "."),
            Kind::RuledLimit => ("Keep the request within ", "."),
            Kind::ImplementationLimit => ("Reduce the work or raise ", "."),
            Kind::Implementation => ("Use an implementation that supports ", "."),
            Kind::Service => ("Check ", " with the service."),
            Kind::Retry => ("You may send ", " again."),
        };
        if let Some(last) = cause.chars().last() {
            cause.push_str(if ".!?".contains(last) { " " } else { ". " });
        }
        let cause = cause.fixed(prefix);
        let pointer = !matches!(
            self.kind,
            Kind::Resource
                | Kind::RuledLimit
                | Kind::ImplementationLimit
                | Kind::Implementation
                | Kind::Service
                | Kind::Retry
        );
        match &self.target {
            target if target.is_empty() => cause.fixed("the root value"),
            target if self.kind == Kind::Resource => cause.value(crate::needs::display_uri(target)),
            // Whoever wrote the description or the context chose the names in a pointer.
            Cow::Owned(target) if pointer => cause.part(&message!("{:?}", target)),
            Cow::Borrowed(target) if pointer => cause.fixed("\"").fixed(target).fixed("\""),
            Cow::Borrowed(target) => cause.fixed(target),
            Cow::Owned(target) => cause.value(target),
        }
        .fixed(suffix)
    }

    pub(crate) fn details(&self) -> serde_json_compat::Value {
        let target = crate::needs::display_value(self.target());
        serde_json_compat::json!({ "kind": self.kind(), "target": target })
    }
}

impl From<&Remedy> for crate::projection::J {
    fn from(remedy: &Remedy) -> Self {
        Self::Raw(remedy.details().to_string())
    }
}
