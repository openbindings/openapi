//! A selected non-success response can become an output,
//! and is unaffected by the success response transform or media selection.
use super::*;
use crate::binding::Selector;
use projection::FailureBody;

type Finding = Result<Compatibility, &'static str>;
type Judgments = Memo<(&'static str, &'static str), Result<Finding, Error>>;
type Facts = BTreeMap<usize, Box<[(String, FailureBody)]>>;

impl Pull<'_> {
    /// Preserve the ordinary comparison, even when an unrelated input
    /// proposal changes a schema shared with another binding. Only rows
    /// that claim all judged parts are current give a conflict precedence.
    pub(super) fn report_selected_failures(
        &mut self,
        order: &[bool],
        matched: &[(openbindings::Binding, targets::Bound)],
        facts: &Facts,
    ) -> Result<(), Error> {
        let judgments = Judgments::default();
        let positions = order
            .iter()
            .enumerate()
            .filter_map(|(at, matched)| matched.then_some(at));
        for (at, (binding, target)) in positions.zip(matched) {
            check(self.control)?;
            // A move is still a proposal. Never attribute a response from
            // another target to the binding before that move is accepted.
            let targets::Bound::Target(unit, targets::Identity::Exact) = target else {
                continue;
            };
            let Some(raw) = binding.data().filter(|v| v.get("failure").is_some()) else {
                continue;
            };
            let Ok(data) = BindingData::for_kind(raw.view(), self.prepared.kind) else {
                continue;
            };
            if data.failure.is_empty() {
                continue;
            }
            let row = &self.round.existing[at];
            let value =
                JsonValue::parse_with_limits(row, crate::admitted_json_limits()).map_err(limit)?;
            debug_assert_eq!(
                value.get("binding").and_then(JsonRef::as_str).as_deref(),
                Some(binding.key())
            );
            let current =
                value.get("status").and_then(JsonRef::as_str).as_deref() == Some("current");
            let assured = value.get("judgedPartsCurrent").and_then(JsonRef::as_bool) == Some(true);
            let mut notices = Vec::new();
            let primary = self.selected_failure(
                binding,
                *unit,
                &data.failure,
                current || assured,
                &mut notices,
                (&judgments, facts),
            )?;
            if primary.is_none() && notices.is_empty() {
                continue;
            }
            let mut updated = BTreeMap::new();
            for member in value.view().members().expect("existing entry") {
                check(self.control)?;
                let key = member.name.as_str().expect("report key").into_owned();
                updated.insert(key, J::Raw(member.value.text().into_owned()));
            }
            if let Some(primary) = primary {
                if assured {
                    // The selected response is a judged difference. Preserve
                    // the other part's uncertainty and remedy as a notice.
                    updated.remove("judgedPartsCurrent");
                    let message = value
                        .get("message")
                        .and_then(JsonRef::as_str)
                        .expect("assured unassessed entry has a message");
                    let mut prior = Row::from([(
                        "message",
                        J::str(&format!(
                            "This finding covers the input and successful responses only. {message}"
                        )),
                    )]);
                    for (from, to) in [("reasonCode", "code"), ("details", "details")] {
                        if let Some(field) = updated.remove(from) {
                            prior.insert(to, field);
                        }
                    }
                    notices.insert(0, prior);
                }
                updated.extend(
                    primary
                        .into_iter()
                        .map(|(name, value)| (name.to_owned(), value)),
                );
            }
            if !notices.is_empty() {
                let mut all = Vec::new();
                if let Some(previous) = value.get("notices").and_then(JsonRef::elements) {
                    for notice in previous {
                        check(self.control)?;
                        all.push(J::Raw(notice.text().into_owned()));
                    }
                }
                all.extend(notices.into_iter().map(J::from));
                updated.insert("notices".to_owned(), J::Arr(all));
            }
            self.round.report += row.len();
            self.round.existing[at] = self.charge(updated)?;
        }
        Ok(())
    }

    fn scalar_result(
        &self,
        judgments: &Judgments,
        held_type: &'static str,
        held_text: &'static str,
        text: &'static str,
    ) -> Result<Finding, Error> {
        once(judgments, (held_type, text), || {
            // At most 16 pairs per pull after all rounds. Reserve the same
            // share for each pair so earlier targets cannot exhaust a later pair.
            let work = (self.options.result_bytes / 16).min(16384);
            if work == 0 {
                return Ok(Err("comparison allowance exhausted"));
            }
            let held = self
                .original
                .schema(JsonValue::parse(held_text).expect("scalar schema literal"));
            let mut limits = ComparisonLimits::default();
            limits.max_work = Some(work);
            let offered = self
                .offered_context
                .schema(JsonValue::parse(text).expect("scalar schema literal"));
            let result =
                compare_with_control(Direction::Output, &held, &offered, &limits, self.control);
            check(self.control)?;
            Ok(result
                .map(|answer| answer.verdict())
                .map_err(|_| "comparison unavailable within limits"))
        })
    }

    fn selected_failure(
        &self,
        binding: &openbindings::Binding,
        target: usize,
        selectors: &[Selector],
        otherwise_current: bool,
        notices: &mut Vec<Row>,
        (judgments, facts): (&Judgments, &Facts),
    ) -> Result<Option<Row>, Error> {
        let unit = &self.prepared.units[target];
        if matches!(
            unit.operation.method(),
            dynamic_openapi_client::inspect::Method::Head
        ) {
            return Ok(None);
        }
        let Some(held) = self.existing_slot(&binding.operation(), true) else {
            return Ok(None);
        };
        if held.schema().view().as_bool() == Some(true)
            || held.schema().view().members().is_some_and(|m| m.len() == 0)
        {
            return Ok(None);
        }
        let Ok(profile) = unit.pull_profile() else {
            return Ok(None);
        };
        // A comparison of just the type is sufficient here only when the
        // remaining fields are annotations. Never strip assertions.
        let scalar = held.schema().view().members().and_then(|mut fields| {
            let allowed = projection::SCALAR_FIELDS;
            if fields.len() > allowed.len()
                || !fields.all(|m| {
                    m.name
                        .as_str()
                        .is_some_and(|key| allowed.contains(&key.as_ref()))
                })
            {
                return None;
            }
            let ty = held.schema().get("type")?.as_str()?;
            projection::simple_scalar(&ty)
        });
        let facts = facts.get(&target);
        // At most one entry per response, in stable order independent of selector order.
        let mut covered = BTreeMap::new();
        for selector in selectors {
            check(self.control)?;
            let range = match *selector {
                Selector::Code(code) => code..code + 1,
                Selector::Class(class) => class * 100..(class + 1) * 100,
            };
            for status in range {
                check(self.control)?;
                if !matches!(status, 304 | 407)
                    && let Some(key) = profile.responses.effective_status(status)
                {
                    covered
                        .entry(key.as_str())
                        .and_modify(|s: &mut u16| *s = (*s).min(status))
                        .or_insert(status);
                }
            }
        }
        let mut examples = [None, None];
        let mut counts = [0usize; 2];
        for (key, status) in covered {
            check(self.control)?;
            let body = facts
                .and_then(|v| {
                    v.binary_search_by_key(&key, |p| p.0.as_str())
                        .ok()
                        .map(|i| v[i].1)
                })
                .unwrap_or(FailureBody::Unknown("response information unavailable"));
            let (index, reason) = match (body, scalar) {
                (FailureBody::Empty, _) => continue,
                (FailureBody::Unknown(reason), _) => (1, reason),
                (FailureBody::Scalar { .. }, None) => (1, "unsupported operation output schema"),
                (FailureBody::Scalar { name, schema }, Some((held_type, held_text))) => {
                    match self.scalar_result(judgments, held_type, held_text, schema)? {
                        Ok(Compatibility::Compatible) => continue,
                        Ok(Compatibility::Incompatible) => (0, name),
                        Ok(Compatibility::Indeterminate) => {
                            (1, "could not be assessed conclusively")
                        }
                        Err(reason) => (1, reason),
                    }
                }
            };
            counts[index] += 1;
            examples[index].get_or_insert((status, key, reason));
        }
        let mut primary = None;
        for (i, example) in examples.into_iter().enumerate() {
            let Some((status, key, reason)) = example else {
                continue;
            };
            let mut details = Row::from([
                ("status", J::Raw(status.to_string())),
                ("response", J::str(key)),
                ("responses", J::Raw(counts[i].to_string())),
            ]);
            let (code, message) = if i == 0 {
                let (held_type, _) = scalar.expect("only a scalar comparison can prove a conflict");
                let offered = reason;
                details.insert("offeredType", J::str(offered));
                details.insert("outputType", J::str(held_type));
                details.insert("media", J::str("application/json"));
                (
                    "failure-output-conflict",
                    format!(
                        "If status {status} is delivered as an output, response {key} allows JSON values of type {offered} that the operation's {held_type} output rejects. Review the failure selection and operation output."
                    ),
                )
            } else {
                (
                    "failure-output-indeterminate",
                    format!(
                        "The check does not establish whether the selected status {status} fits the operation output ({reason})."
                    ),
                )
            };
            if otherwise_current && i == 0 {
                let remedy = Remedy::obi_document(format!(
                    "/bindings/{}",
                    crate::request::pointer_token(binding.key())
                ))
                .stated();
                primary = Some(labelled("unassessed", code, &message, &remedy, details));
            } else {
                notices.push(notice("code", code, &message, None, details));
            }
        }
        Ok(primary)
    }
}
