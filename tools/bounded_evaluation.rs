// Appended to the conformance runner in a private test workspace only.
#[tokio::test(flavor = "current_thread")]
async fn bounded_evaluation() {
    let mut seen = Vec::new();
    for file in [CORPUS_31.requests, CORPUS_31.responses] {
        let rows = JsonValue::parse(file).unwrap();
        for row in rows.view().elements().unwrap() {
            let Some(stage) = row
                .get("host")
                .and_then(|h| string(h, "boundedEvaluationFails"))
            else {
                continue;
            };
            let id = string(row, "id").unwrap().into_owned();
            seen.push(id.clone());
            eprintln!("bounded: {id} {stage}");
            let run = invoke(row).await.unwrap();
            assert!(run.values.is_empty());
            assert_eq!(run.profile_refusal, None);
            let code = run.terminal.as_ref().unwrap_err().code().to_owned();
            match (id.as_str(), &*stage) {
                ("Q140", "input") => {
                    request_class(row, &run).unwrap();
                    assert_eq!(code, "ERR_REFUSED");
                    assert_eq!(run.call_refusal.as_deref(), Some("expression-limit"));
                    assert_eq!(run.refusal_class, Some(RefusalClass::NotSupported));
                    assert!(run.sent.is_empty());
                }
                ("S037", "output") => {
                    response_class(row, &run).unwrap();
                    assert_eq!(code, "openbindings.openapi.response");
                    assert_eq!(run.sent.len(), 1);
                    assert_eq!(run.sent[0].method, "GET");
                    assert_eq!(run.sent[0].target, "https://api.example/items");
                }
                _ => panic!("unexpected host condition for {id}"),
            }
        }
    }
    assert_eq!(seen, ["Q140", "S037"]);
}
