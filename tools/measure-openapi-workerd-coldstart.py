"""Build the workerd harness in cold-start variants and measure each on workerd, offline.

A variant names a Cargo profile of the harness crate, optional wasm-bindgen and wasm-opt
arguments, and optional V8 flags for workerd (which a Workers deployment cannot set).
Every build and workerd run can go under a memory watchdog taking
`<stdout-file> <status-file> -- <command>`. Results land in the worktree's
target/openapi-workerd-coldstart/<variant><label>/results.json, whatever CARGO_TARGET_DIR is.
"""
from pathlib import Path
import argparse
import json
import os
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
HARNESS = ROOT / "examples/openapi-workerd-harness"
BINDGEN_VERSION = "0.2.129"

# name: (cargo profile, wasm-bindgen arguments, wasm-opt arguments, V8 flags[, runner arguments])
VARIANTS = {
    "release": ("release", [], None, []),
    "release-nonames": ("release", ["--remove-name-section"], None, []),
    "fat": ("cs-fat", [], None, []),
    "fat-s": ("cs-fat-s", [], None, []),
    "fat-z": ("cs-fat-z", [], None, []),
    "thin-s": ("cs-thin-s", [], None, []),
    "cgu16": ("cs-cgu16", [], None, []),
    "abort": ("cs-abort", [], None, []),
    "strip": ("cs-strip", [], None, []),
    "release-opt-O": ("release", [], ["-O"], []),
    "release-opt-O3": ("release", [], ["-O3"], []),
    "release-opt-Os": ("release", [], ["-Os"], []),
    "release-opt-Oz": ("release", [], ["-Oz"], []),
    "fat-s-opt-Os": ("cs-fat-s", [], ["-Os"], []),
    "fat-s-nonames": ("cs-fat-s", ["--remove-name-section"], None, []),
    "fat-s-opt-Os-nonames": ("cs-fat-s", ["--remove-name-section"], ["-Os"], []),
    "fat-z-opt-Oz-nonames": ("cs-fat-z", ["--remove-name-section"], ["-Oz"], []),
    "fat-nonames": ("cs-fat", ["--remove-name-section"], None, []),
    "fat-opt-O-nonames": ("cs-fat", ["--remove-name-section"], ["-O"], []),
    "fat-opt-O3-nonames": ("cs-fat", ["--remove-name-section"], ["-O3"], []),
    # Diagnostic only: V8 flags that move or remove compilation.
    "release-eager": ("release", [], None, ["--no-wasm-lazy-compilation"]),
    "release-liftoff-only": ("release", [], None, ["--liftoff-only"]),
    "release-no-tier-up": ("release", [], None, ["--no-wasm-tier-up"]),
    "release-lazy-validation": ("release", [], None, ["--wasm-lazy-validation"]),
    # A warm-up at module evaluation, before any request (warmup.mjs).
    "release-warmup": ("release", [], None, [], ["--warmup"]),
    # The binding invoker alone: no operation schemas prepared, no values validated.
    "release-binding": ("release", [], None, [], ["--binding-only"]),
    "fat-s-nonames-warmup": ("cs-fat-s", ["--remove-name-section"], None, [], ["--warmup"]),
    # Measurement only: the warm-up instance gets fixed bytes for random values.
    "fat-s-nonames-warmup-fill": ("cs-fat-s", ["--remove-name-section"], None, [],
                                  ["--warmup", "--warmup-fill-random"]),
    "fat-s-nonames-binding": ("cs-fat-s", ["--remove-name-section"], None, [], ["--binding-only"]),
    "fat-s-eager": ("cs-fat-s", [], None, ["--no-wasm-lazy-compilation"]),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("variants", nargs="+", help="variant names: " + ", ".join(VARIANTS))
    parser.add_argument("--workerd", type=Path, required=True, help="workerd binary that serves the Worker")
    parser.add_argument("--wasm-bindgen", default="wasm-bindgen", help="wasm-bindgen " + BINDGEN_VERSION + " CLI")
    parser.add_argument("--wasm-opt", help="an offline wasm-opt binary, for variants that use one")
    parser.add_argument("--watchdog", type=Path, help="run each step under this memory watchdog script")
    parser.add_argument("--runs", type=int, default=3, help="fresh workerd processes per variant")
    parser.add_argument("--rounds", type=int, default=5, help="warm rounds of the steps per process")
    parser.add_argument("--trace", action="store_true", help="add one process with V8's compilation trace")
    parser.add_argument("--manifest", type=Path, default=HARNESS / "Cargo.toml",
                        help="harness manifest; a scratch copy builds a prototype against a changed adapter")
    parser.add_argument("--label", default="", help="suffix for the results directory, for a scratch build")
    args = parser.parse_args()
    unknown = [v for v in args.variants if v not in VARIANTS]
    if unknown:
        raise SystemExit(f"Unknown variants: {', '.join(unknown)}")
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "CARGO_NET_OFFLINE": "true"}
    version = subprocess.run([args.wasm_bindgen, "--version"], capture_output=True, text=True).stdout.split()
    if version[-1:] != [BINDGEN_VERSION]:
        raise SystemExit(f"wasm-bindgen {BINDGEN_VERSION} is required; found {' '.join(version) or 'none'}")

    def step(out, label, command):
        command = list(map(str, command))
        print("+ " + " ".join(command), flush=True)
        if args.watchdog:
            command = [sys.executable, str(args.watchdog), str(out / f"{label}.out"),
                       str(out / f"{label}.status.json"), "--", *command]
        if subprocess.run(command, cwd=ROOT, env=env).returncode:
            raise SystemExit(f"Failed: {label} ({out})")

    for name in args.variants:
        profile, bindgen, wasm_opt, v8, *runner = VARIANTS[name]
        runner = runner[0] if runner else []
        out = ROOT / "target" / "openapi-workerd-coldstart" / (name + args.label)
        out.mkdir(parents=True, exist_ok=True)
        step(out, "build", ["cargo", "build", "--locked", "--offline", "--profile", profile,
                            "--target", "wasm32-unknown-unknown", "--manifest-path", args.manifest.resolve()])
        built = target / "wasm32-unknown-unknown" / profile / "openapi_workerd_harness.wasm"
        generated = out / "generated"
        shutil.rmtree(generated, ignore_errors=True)
        step(out, "wasm-bindgen", [args.wasm_bindgen, "--target", "web", *bindgen, "--out-dir", generated, built])
        module = generated / "openapi_workerd_harness_bg.wasm"
        if wasm_opt:
            if not args.wasm_opt:
                raise SystemExit(f"{name} needs --wasm-opt")
            optimized = out / "optimized.wasm"
            step(out, "wasm-opt", [args.wasm_opt, *wasm_opt, module, "-o", optimized])
            shutil.move(optimized, module)
        flags = [f"--v8-flag={flag}" for flag in v8]
        step(out, "workerd", ["node", HARNESS / "coldstart.mjs", "--workerd", args.workerd.resolve(),
                              "--generated", generated, "--out", out, "--runs", args.runs,
                              "--rounds", args.rounds, *flags, *runner, *(["--trace"] if args.trace else [])])
        summary = json.loads((out / "results.json").read_text()).get("summary", {})
        print(f"{name}{args.label}: cold first request {summary.get('firstRequestMs', {}).get('cold')}", flush=True)


if __name__ == "__main__":
    main()
