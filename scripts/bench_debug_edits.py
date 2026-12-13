"""Compare warm Flux and Cargo debug builds after checking the same edit.

On arm64 macOS, stage flux, fluxc and flux-builtins.flib in target/release,
then run python3 scripts/bench_debug_edits.py > results.json. The pinned
consumer dependencies must be available offline. Each compiler gets an
independent workspace and each Flux version a new daemon for each project.
Use --arena to edit a public function in a local copy of flux-arena instead.
Use --bridge for a three-crate workspace with no registry dependencies.
No timing flags run inside a sample.
"""

import argparse
from contextlib import ExitStack, contextmanager
from functools import partial
from itertools import permutations
import json
import os
from pathlib import Path
import random
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time


FIXTURES = Path(__file__).resolve().parents[1] / "crates/flux-cli/tests/fixtures"
DEPENDENCIES = {
    "rayon": 'rayon = "=1.12.0"',
    "futures-util": 'corpus_subject = { package = "futures-util", version = "=0.3.34" }',
}
EXPERIMENTS = """
    PARALLEL_BUILTIN_PREFIX SHARED_BUILTIN_MIR COMPACT_DEBUG SMALL_EXECUTABLE_UNITS
    SPLIT_LINK_ARCHIVES BATCH_BUILD_HOSTS PIPELINE_ENCODING RELINK_SYMBOLS
    BUILD_DEPENDENCIES CHECKED_DECLARATIONS CHECKED_BUILD BATCH_LIBRARY_FRESHNESS
    STREAM_NATIVE_LINK DEFER_NATIVE_CLOSURES NATIVE_ROOT_SPLIT NATIVE_BUILD_DEPENDENCIES
    FILE_BACKED_MIR NATIVE_ORDINALS PROMOTE_CHECKED_LIBRARIES NATIVE_OBJECT_CACHE
    CHECKED_EXECUTABLE NATIVE_SYMBOLS NATIVE_IMPORTED_ROOTS ISOLATE_NATIVE_EDIT
    LIBRARY_INTERFACE_REUSE RELOCATED_INTERFACE DEBUG_SPECIALIZATIONS
    LIBRARY_ROOTS LIBRARY_COLLECTION LIBRARY_IR_REUSE REUSE_LIBRARY_ANALYSIS
    LIBRARY_NATIVE_REUSE OVERLAP_STABLE_METADATA
    LIBRARY_UNITS STABLE_LIBRARY_SYMBOLS ENTRY_LINK EARLY_ROOT_SPLIT
    DEBUG_MACRO_HOSTS PARALLEL_COLD_HOSTS
    BODY_DELTA WARM_PLAN WARM_PARSE FRONT_END_KEYS CHECK_GRAPH CHECK_ADDITIONS
    ADDITION_RELINK BUILTIN_OWNERSHIP DIRECT_BUILD_CLIENT PARALLEL_HOST_CHECK
    HOST_FRESHNESS BATCH_CHECK_HOSTS CACHED_HOST_SDK PARALLEL_CHECK_INPUTS
    PREFETCH_CHECK_GRAPH OVERLAP_CHECK_HOSTS CHECK_EDIT_STAMPS CHECK_DEPENDENCY_PROOF
    KEEP_EDITED_DEPENDENCIES STAGE_CLEANUP_PROOF CHECK_NAME_FILTER COLD_CHECK_RETENTION
    LAZY_DATA_VALUES UNUSED_EXPORTS CHECK_PREFIX_CACHE ENTRY_PROBE SYNC_CHECK_CACHE
    PROMOTE_EDITED_LIBRARIES PUBLIC_BODY_CHECK SINGLE_PROBE UNREAD_SPECIALIZATIONS
    DIRECT_BUILTIN_ROOTS REUSE_SPECIALIZATION_GRAPH
""".split()


def write_changed(path, text):
    if not path.exists() or path.read_text() != text:
        path.write_text(text)


def sources(root, consumer, value, width, arity, unused, stale=False, caller_delta=0,
            expression=False, arena="", bridge=False):
    params = ", ".join(f"x{i}: u32" for i in range(arity))
    terms = "".join(f" + x{i}" for i in range(arity))
    body = f"let mut a = Arena::new(); let id = a.alloc({value}); a[id]" if arena else value
    visibility = "pub " if arena else ""
    # In the bridge graph, only main calls the function that changes arity.
    extra = ""
    if bridge:
        total = " + ".join(f"x{i}" for i in range(arity)) or "0"
        extra = f"pub fn extra({params}) -> u32 {{ {total} }}\n"
        params = terms = ""
    library = (
        f"{arena}{visibility}fn body() -> u32 {{\n    {body}\n}}\n"
        f"pub fn value({params}) -> [u32; {width}] {{ [body(){terms}; {width}] }}\n"
        f"pub fn unused() -> [u32; {unused}] {{ [0; {unused}] }}\n"
        f"{extra}"
    )
    write_changed(root / "perf-marker/src/lib.rs", library)
    if not stale:
        values = list(range(1, arity + 1))
        if caller_delta:
            values[0] = f"{caller_delta} + 1" if expression else caller_delta + 1
        args = ", ".join(map(str, values))
        function = "perf_marker::extra" if bridge else "perf_marker::value"
        write_changed(root / "src/main.rs", consumer.replace(f"{function}()", f"{function}({args})"))


def request(command, root, env, expected_error=None, *, trace=False):
    start = time.perf_counter_ns()
    result = subprocess.run(command, cwd=root, env=env, capture_output=True, text=True, timeout=300)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if "not using the flux daemon" in result.stderr or result.returncode < 0:
        raise RuntimeError(result.stderr)
    if expected_error:
        if not result.returncode or not all(part in result.stderr for part in expected_error):
            raise RuntimeError(f"expected {expected_error} from {command}\n{result.stderr}")
    elif result.returncode:
        raise RuntimeError(f"{command}\n{result.stderr}")
    return result.stderr if trace else elapsed


def edits(samples):
    width, arity, unused = 2, 0, 1
    for value in range(100, 104):
        yield None, value, width, arity, unused, 0
    time.sleep(2.1)  # Let the initial cache files pass the daemon's timestamp guard.
    for _ in range(samples):
        value += 1
        yield "body", value, width, arity, unused, 0
        yield "unchanged", value, width, arity, unused, 0
    for _ in range(samples):
        unused += 1
        yield "unused_api", value, width, arity, unused, 0
    for _ in range(samples):
        width += 1
        yield "return_type", value, width, arity, unused, 0
    for _ in range(samples):
        arity += 1
        yield "argument_and_caller", value, width, arity, unused, 0
    for delta in range(1, samples + 1):
        yield "caller_body", value, width, arity, unused, delta
    # Keep arithmetic separate from the single-token argument workload.
    for delta in range(1, samples + 1):
        yield "caller_expression", value, width, arity, unused, delta


@contextmanager
def serve(compiler, flux, env, socket, log):
    with log.open("w") as output, subprocess.Popen(
        ["/usr/bin/time", "-l", compiler / "fluxc", "package-driver", "daemon", "--no-watch"],
        cwd=flux, env=env, stdout=output, stderr=output, start_new_session=True,
    ) as daemon:
        pid = None
        try:
            for _ in range(200):
                if socket.is_socket() or daemon.poll() is not None:
                    break
                time.sleep(0.025)
            if not socket.is_socket():
                raise RuntimeError(log.read_text() or "daemon startup timed out")
            pid = int(subprocess.check_output(["pgrep", "-P", str(daemon.pid)]))
            yield pid
        finally:
            if daemon.poll() is None:
                if pid is None:
                    os.killpg(daemon.pid, signal.SIGTERM)
                else:
                    os.kill(pid, signal.SIGTERM)
                daemon.wait(timeout=10)


def compare(project, args, scratch):
    name = f"{project}-perf-consumer"
    bridge = project == "bridge"
    arena = ""
    if project == "arena":
        arena_src = FIXTURES.parents[2] / "flux-arena/src"
        arena = (arena_src / "lib.rs").read_text() + "\n"
        program = 'fn main() { println!("public body {}", perf_marker::body()); }\n'
    elif not bridge:
        program = (FIXTURES / project / "consumer.rs.txt").read_text()
    edit = partial(sources, arena=arena, bridge=bridge)
    offset = arena.count("\n")
    cargo = scratch / "cargo"
    (cargo / "src").mkdir(parents=True)
    if arena:
        shutil.copytree(arena_src, cargo / "perf-marker/src")
    else:
        (cargo / "perf-marker/src").mkdir(parents=True)
    dependency = DEPENDENCIES.get(project, "")
    if bridge:
        dependency = 'perf_bridge = { path = "perf-bridge" }'
        middle = cargo / "perf-bridge"
        (middle / "src").mkdir(parents=True)
        (middle / "Cargo.toml").write_text(
            '[package]\nname = "perf_bridge"\nversion = "0.0.0"\nedition = "2024"\n'
            '[dependencies]\nperf_marker = { path = "../perf-marker" }\n'
        )
        (middle / "src/lib.rs").write_text(
            "pub fn read() -> (u32, usize) {\n    let values = perf_marker::value();\n"
            "    (values[0], values.len())\n}\n"
        )
        consumer = (
            'fn main() {\n    let marker = perf_bridge::read();\n'
            '    println!("build marker {} {}", marker.0 + perf_marker::extra(), marker.1);\n}\n'
        )
    else:
        consumer = program.replace(
            "fn main() {",
            'fn main() {\n    let marker = perf_marker::value();\n'
            '    println!("build marker {} {}", marker[0], marker.len());',
            1,
        )
    (cargo / "Cargo.toml").write_text(
        f'[workspace]\n[package]\nname = "{name}"\nversion = "0.0.0"\nedition = "2024"\n'
        f'[dependencies]\n{dependency}\nperf_marker = {{ path = "perf-marker" }}\n'
        '[profile.dev]\npanic = "abort"\ndebug = 0\n'
    )
    (cargo / "perf-marker/Cargo.toml").write_text(
        '[package]\nname = "perf_marker"\nversion = "0.0.0"\nedition = "2024"\n'
    )
    edit(cargo, consumer, 100, 2, 0, 1)
    subprocess.run([args.cargo, "generate-lockfile", "--offline"], cwd=cargo, check=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("FLUX_")}
    env.update({f"FLUX_EXPERIMENT_{k}": "1" for k in EXPERIMENTS})
    if bridge:
        env.update(FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES="1",
                   FLUX_EXPERIMENT_INDEPENDENT_SPECIALIZATIONS="1",
                   FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES="1")
    env["FLUX_EXPERIMENTAL_NATIVE_LINK"] = "cutoff"
    lanes = {"cargo": (cargo, args.cargo, os.environ)}
    compilers = {"flux": args.compiler}
    if args.baseline_compiler:
        compilers["baseline"] = args.baseline_compiler.resolve()
    selection = ["--offline", "-p", name, "-j8"]
    rng = random.Random(29203)
    orders = {}
    rows = {}
    pids = {}
    with ExitStack() as servers:
        for label, compiler in compilers.items():
            root = scratch / label
            shutil.copytree(cargo, root)
            socket = scratch / f"{label}.sock"
            environment = dict(env, FLUX_DAEMON_SOCKET=str(socket))
            lanes[label] = (root, compiler / "flux", environment)
            pids[label] = servers.enter_context(
                serve(compiler, root, environment, socket, scratch / f"{label}.log")
            )
        for kind, value, width, arity, unused, delta in edits(args.samples):
            row = {}
            outputs = []
            # A request immediately after Cargo can be slower. Balance which
            # tool runs first and which tool it follows for each edit kind.
            if not orders.get(kind):
                orders[kind] = list(permutations(lanes))
                rng.shuffle(orders[kind])
            for label in orders[kind].pop():
                root, client, environment = lanes[label]
                edit(
                    root, consumer, value, width, arity, unused,
                    caller_delta=delta, expression=kind == "caller_expression",
                )
                check = request([client, "check", *selection], root, environment)
                build = request([client, "build", *selection], root, environment)
                directory = "target/flux/debug" if label in compilers else "target/debug"
                start = time.perf_counter_ns()
                run = subprocess.run([root / directory / name], cwd=root, capture_output=True, timeout=60)
                runtime = (time.perf_counter_ns() - start) / 1e6
                marker = f"build marker {value + arity * (arity + 1) // 2 + delta} {width}\n".encode()
                if run.returncode or not run.stdout.startswith(marker):
                    raise RuntimeError(f"{label} expected {marker!r}, got {run}")
                outputs.append((run.stdout, run.stderr))
                row[label] = dict(check_ms=check, build_ms=build, total_ms=check + build, run_ms=runtime)
            if len(set(outputs)) != 1:
                raise RuntimeError(f"output mismatch for {kind}: {outputs!r}")
            if kind:
                for label, pid in pids.items():
                    rss = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)])
                    row[label]["rss_mib"] = int(rss) / 1024
                rows.setdefault(kind, []).append(row)

        # Probe one more valid signature edit outside the timed samples.
        proof = {}
        if bridge:
            for label in compilers:
                root, client, environment = lanes[label]
                edit(root, consumer, value, width, arity + 1, unused)
                proof[label] = {}
                for action in ("check", "build"):
                    log = request([client, action, "--timings", *selection], root, environment, trace=True)
                    proof[label][action] = "reused independent library perf_bridge from archive" in log

        for root, client, environment in lanes.values():
            # Both operations still have to diagnose changes in an export
            # that the executable never names.
            library = root / "perf-marker/src/lib.rs"
            valid = library.read_text()
            write_changed(library, valid.replace(f"[0; {unused}]", f"[false; {unused}]"))
            for action in ("check", "build"):
                request([client, action, *selection], root, environment, ("mismatched types", f"lib.rs:{offset + 5}:"))
            # Keep token width and all surrounding syntax identical. A stale
            # argument proof would let either check or build accept 2**32.
            edit(root, consumer, value, width, arity, unused, caller_delta=2**31 - 1)
            request([client, "check", *selection], root, environment)
            edit(root, consumer, value, width, arity, unused, caller_delta=2**32 - 1)
            for action in ("check", "build"):
                request([client, action, *selection], root, environment, ("literal out of range", "main.rs:"))
            # The new literal fits in u32, but adding one to it overflows.
            for delta in (2**32 - 3, 2**32 - 2):
                edit(root, consumer, value, width, arity, unused, caller_delta=delta, expression=True)
                for action in ("check", "build"):
                    request([client, action, *selection], root, environment)
            edit(root, consumer, value, width, arity, unused, caller_delta=2**32 - 1, expression=True)
            # rustc reports this MIR lint during code generation. Flux also
            # reports it during check, including when a daemon handles it.
            for action in (("build",) if root == cargo else ("check", "build")):
                request([client, action, *selection], root, environment, ("will overflow", "main.rs:"))
            edit(root, consumer, value, width, arity, unused)
            edit(root, consumer, value, width, arity + 1, unused, stale=True)
            for action in ("check", "build"):
                request([client, action, *selection], root, environment, ("argument", "main.rs:"))
            edit(root, consumer, '"wrong"', width, arity, unused)
            request([client, "check", *selection], root, environment, ("mismatched types", f"lib.rs:{offset + 2}:"))
    stats = {}
    for label in compilers:
        log = (scratch / f"{label}.log").read_text()
        key = "daemon_peak_rss_mib" if label == "flux" else "baseline_peak_rss_mib"
        stats[key] = int(re.search(r"(\d+)\s+maximum resident set size", log)[1]) / 2**20
    medians = {
        kind: {
            lane: {key: round(statistics.median(r[lane][key] for r in trials), 3) for key in trials[0][lane]}
            for lane in lanes
        }
        for kind, trials in rows.items()
    }
    if bridge:
        stats["archive_probe"] = proof
    return dict(medians=medians, rows=rows, lockfile=(cargo / "Cargo.lock").read_text(), **stats)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compiler", type=Path, default=Path("target/release"))
    parser.add_argument("--baseline-compiler", type=Path, help="also run a second staged Flux compiler directory")
    parser.add_argument("--cargo", default="cargo")
    parser.add_argument("--samples", type=int, default=7)
    projects = parser.add_mutually_exclusive_group()
    projects.add_argument("--arena", dest="project", action="store_const", const="arena",
                          help="benchmark public edits in flux-arena")
    projects.add_argument("--bridge", dest="project", action="store_const", const="bridge",
                          help="benchmark reuse of an independent intermediate library")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    args.compiler = args.compiler.resolve()
    report = {}
    for project in ([args.project] if args.project else DEPENDENCIES):
        print(f"Measuring {project}", file=sys.stderr)
        with tempfile.TemporaryDirectory(prefix="flux-edits-", dir="/tmp") as scratch:
            report[project] = compare(project, args, Path(scratch))
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
