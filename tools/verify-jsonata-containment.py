"""Check that JSONata expressions are contained, metered and exact, offline.

Runs the evaluator's tests on this machine and inside a WebAssembly host, then the adapter's
tests of expressions that fail, reach a limit or are cancelled, then the replay of the
conformance vectors that bound the steps. Needs the wasm32-wasip1 target and Node.js.
"""
import os
from pathlib import Path
from subprocess import run
import sys

ROOT = Path(__file__).resolve().parents[1]
CARGO = ["cargo", "test", "--locked", "--offline"]
ADAPTER = ["expressions", "jsonata_concurrency", "jsonata_containment", "native_carriage",
           "in_flight_cancellation"]


def step(name, command, **env):
    print(f"\n== {name}", flush=True)
    run(command, cwd=ROOT, env=os.environ | env, check=True)


step("Evaluator on this machine", [*CARGO, "-p", "openbindings-jsonata"])
# The interpreter that holds the evaluator is itself WebAssembly here, as in a Worker.
step("Evaluator in a WebAssembly host",
     [*CARGO, "--release", "--target", "wasm32-wasip1", "-p", "openbindings-jsonata", "--tests"],
     CARGO_TARGET_WASM32_WASIP1_RUNNER=f"node --no-warnings {ROOT / 'tools/wasi-test-runner.mjs'}")
step("Adapter's cancellation checks",
     [*CARGO, "-p", "openbindings-openapi", "--lib", "expression::"])
step("Adapter's calls", [*CARGO, "-p", "openbindings-openapi",
                         *(arg for name in ADAPTER for arg in ("--test", name)),
                         "--", "--nocapture"])
step("Step bound replay", [sys.executable, ROOT / "tools/verify-openapi-host-limits.py"])
print("\nJSONata containment verified")
