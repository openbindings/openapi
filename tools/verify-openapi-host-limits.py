"""Replay Q140 and S037 with a real guest step bound in a temporary host."""
import os
from pathlib import Path
from shutil import copy2, copytree, ignore_patterns
from subprocess import run, STDOUT, PIPE
from tempfile import TemporaryDirectory
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
TEST = ["cargo", "test", "--offline", "--locked", "-p", "openbindings-openapi",
        "--test", "conformance"]
SHOW = ["--", "--nocapture"]


def once(text, anchor, name):
    if text.count(anchor) != 1:
        raise SystemExit(f"Review the test overlay for {name} before replay")


def before(path, anchor, extra):
    text = path.read_text(encoding="utf-8")
    once(text, anchor, path.name)
    path.write_text(text.replace(anchor, extra + anchor), encoding="utf-8")


def replay(root):
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "README.md"):
        copy2(ROOT / name, root / name)
    for name in ("crates", "examples"):
        copytree(ROOT / name, root / name, ignore=ignore_patterns("target", ".git", "node_modules"))
    # A shared target can otherwise reuse this test guest for the ordinary
    # workspace. Give only the disposable package a distinct Cargo fingerprint.
    guest = root / "crates/openbindings-jsonata"
    tag = "fixture-" + uuid4().hex
    with (guest / "Cargo.toml").open("a", encoding="utf-8") as dst:
        dst.write(f"\n[features]\n{tag} = []\n")
    wire = guest / "src/wire.rs"
    # Apply the same zero-step budget as syntax admission, this time to
    # evaluation with the original input and bindings. Keep the guest intact.
    budget = 'Part::Text(r#","limits":{"steps":0}"#)'
    once(wire.read_text(encoding="utf-8"), f"request(expression, &[{budget}])", wire.name)
    push = f"\n    members.push({budget});"
    before(wire, "    request(expression, &members)", push + r'''
    eprintln!("bounded: evaluation {}", if variables.is_empty() { "input" } else { "output" });
''')
    before(wire, '    if let Some(error) = response.get("error") {', '''
    let code = response.get("error").and_then(|e| e.get("code")).and_then(|c| c.as_str());
    eprintln!("bounded: guest {}", code.as_deref().unwrap_or("no error"));
''')
    runner = root / "crates/openbindings-openapi/tests/conformance.rs"
    before(runner, "    let sent = host.sent.borrow().clone();", '''
    if string(vector, "id").as_deref() == Some("S037") {
        let diagnostic = control.diagnostic().unwrap();
        let why = diagnostic.downcast_ref::<OpenApiDiagnostic>().unwrap();
        assert_eq!(why.response_reason().unwrap().code(), "expression-limit");
        assert_eq!(why.response().unwrap().status(), 200);
        assert!(host.replies.borrow().is_empty());
    }
''')
    fixture = Path(__file__).with_name("bounded_evaluation.rs").read_text(encoding="utf-8")
    with runner.open("a", encoding="utf-8") as dst:
        dst.write(fixture)
    command = TEST + [f"--features=openbindings-jsonata/{tag}"] + SHOW + ["--exact", "bounded_evaluation"]
    result = run(command, cwd=root, stdout=PIPE, stderr=STDOUT, text=True)
    print(result.stdout, flush=True)
    result.check_returncode()
    trace = [line[line.index("bounded: "):] for line in result.stdout.splitlines() if "bounded: " in line]
    if trace != ["bounded: Q140 input", "bounded: evaluation input", "bounded: guest U1006",
                 "bounded: S037 output", "bounded: evaluation output", "bounded: guest U1006"]:
        raise SystemExit(f"Unexpected evaluation trace: {trace}")


if __name__ == "__main__":
    if "CONFORMANCE_BLESS" in os.environ:
        raise SystemExit("Run without CONFORMANCE_BLESS")
    run(TEST + SHOW, cwd=ROOT, check=True)
    try:
        with TemporaryDirectory() as tmp:
            replay(Path(tmp))
    finally:
        # Verify the ordinary runner still enforces the same coverage ledger.
        run(TEST + SHOW, cwd=ROOT, check=True)
