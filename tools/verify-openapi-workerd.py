"""Build the workerd harness Worker and run it on a local workerd binary, offline.

Each step can run under a memory watchdog taking `<stdout-file> <status-file> -- <command>`.
Results land in target/openapi-workerd/results.json.
"""
from pathlib import Path
import argparse
import os
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
HARNESS = ROOT / "examples/openapi-workerd-harness"
BINDGEN_VERSION = "0.2.129"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workerd", type=Path, required=True, help="workerd binary that serves the Worker")
    parser.add_argument("--wasm-bindgen", default="wasm-bindgen", help="wasm-bindgen " + BINDGEN_VERSION + " CLI")
    parser.add_argument("--watchdog", type=Path, help="run each step under this memory watchdog script")
    parser.add_argument("--runs", type=int, default=3, help="fresh workerd processes for measurement")
    parser.add_argument("--calls", type=int, default=200, help="sequential calls per timed batch")
    parser.add_argument("--batches", type=int, default=5, help="timed batches per lane per process")
    args = parser.parse_args()
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    out = target / "openapi-workerd"
    out.mkdir(parents=True, exist_ok=True)
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "CARGO_NET_OFFLINE": "true"}
    version = subprocess.run([args.wasm_bindgen, "--version"], capture_output=True, text=True).stdout.split()
    if version[-1:] != [BINDGEN_VERSION]:
        raise SystemExit(f"wasm-bindgen {BINDGEN_VERSION} is required; found {' '.join(version) or 'none'}")

    def step(label, command):
        command = list(map(str, command))
        print("+ " + " ".join(command), flush=True)
        if args.watchdog:
            command = [sys.executable, str(args.watchdog), str(out / f"{label}.out"), str(out / f"{label}.status.json"), "--", *command]
        if subprocess.run(command, cwd=ROOT, env=env).returncode:
            raise SystemExit(f"Failed: {label}")

    step("build", ["cargo", "build", "--locked", "--offline", "--release", "--target", "wasm32-unknown-unknown",
                   "--manifest-path", HARNESS / "Cargo.toml"])
    generated = out / "generated"
    shutil.rmtree(generated, ignore_errors=True)
    step("wasm-bindgen", [args.wasm_bindgen, "--target", "web", "--out-dir", generated,
                          target / "wasm32-unknown-unknown/release/openapi_workerd_harness.wasm"])
    step("workerd", ["node", HARNESS / "run.mjs", "--workerd", args.workerd.resolve(), "--generated", generated,
                     "--out", out, "--runs", args.runs, "--calls", args.calls, "--batches", args.batches])
    print(f"Results: {out / 'results.json'}")


if __name__ == "__main__":
    main()
