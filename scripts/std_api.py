#!/usr/bin/env python3
"""Snapshot the public std surface of an installed rustc with rust-src."""
from __future__ import annotations

import argparse
from collections import Counter
from hashlib import file_digest
import json
import os
from pathlib import Path
import re
import subprocess


CRATES = ("std", "core", "alloc", "std_detect")
RUSTDOC_FORMAT = 61


def item_kind(item):
    inner = item["inner"]
    if isinstance(inner, str):
        return inner, {}
    return next(iter(inner.items()))


class Rustdoc:
    def __init__(self, file, target):
        self.name = file.stem
        data = json.loads(file.read_bytes())
        if data["format_version"] != RUSTDOC_FORMAT or data["target"]["triple"] != target:
            raise ValueError(f"unexpected rustdoc format or target in {file}")
        self.items = {int(key): value for key, value in data["index"].items()}
        self.paths = {int(key): value for key, value in data["paths"].items()}
        self.definitions = {
            (tuple(path["path"]), path["kind"]): self.items[key]
            for key, path in self.paths.items()
            if path["crate_id"] == 0 and key in self.items
        }
        self.root = self.items[data["root"]]


def unstable(item):
    stability = item["stability"]
    return {stability["feature"]} if stability and stability["level"] == "unstable" else set()


class Surface:
    def __init__(self, docs):
        self.docs = docs
        self.entries = {}
        self.unexpanded = set()
        self.visit(docs["std"], docs["std"].root, "std", set(), set())
        # std's primitive pages list only impls rustdoc found in std's own
        # index. Core and alloc also define methods on those same types.
        for name in ("core", "alloc"):
            doc = docs[name]
            for item in doc.items.values():
                if item_kind(item)[0] == "primitive":
                    self.visit(doc, item, "", set(), set())

    def visit(self, doc, item, path, gates, visiting, flatten=False, position="export"):
        identity = (doc.name, item["id"])
        if identity in visiting:
            self.unexpanded.add((path, "recursive re-export"))
            return
        kind, data = item_kind(item)
        gates = gates | unstable(item)
        visiting = visiting | {identity}

        if kind == "use":
            name = data["name"]
            if name == "_":
                return  # Anonymous trait imports have no callable path.
            if not data["is_glob"]:
                path = f"{path}::{name}"
            target_id = data["id"]
            target = doc.items.get(target_id)
            source = doc
            if target is None and (summary := doc.paths.get(target_id)):
                canonical = tuple(summary["path"])
                source = self.docs.get(canonical[0])
                if source is not None:
                    target = source.definitions.get((canonical, summary["kind"]))
            if target is None and target_id is None and data["source"] == name:
                # Primitive re-exports have no DefId in rustdoc JSON.
                expected = (("core", name), "primitive")
                if expected in self.docs["core"].definitions:
                    self.record(doc, item, path, "primitive", position, gates)
                    return
            if target is None:
                self.unexpanded.add((path, data["source"]))
                return
            self.visit(source, target, path, gates, visiting, data["is_glob"])
            return

        if not flatten:
            if kind == "primitive":
                # Rustdoc inserts primitive pages in the crate root. They are
                # distinct from the identically named modules in that scope.
                path = f"<{item['name']}>"
                position = "primitive"
            self.record(doc, item, path, kind, position, gates)

        if kind == "module":
            for key in data["items"]:
                child = doc.items[key]
                if child["visibility"] != "public":
                    continue
                child_path = path if item_kind(child)[0] == "use" else f"{path}::{child['name']}"
                self.visit(doc, child, child_path, gates, visiting)
        if kind in ("trait", "enum", "struct", "union", "variant", "primitive"):
            self.members(doc, kind, data, path, gates, visiting)

    def record(self, doc, item, path, kind, position, gates):
        self.entries[(path, kind, position, doc.name, item["id"], *sorted(gates))] = {
            "path": path,
            "kind": kind,
            "position": position,
            "rustdoc": [doc.name, item["id"]],
            "stability": item["stability"],
            "const_stability": item["const_stability"],
            "deprecated": item["deprecation"] is not None,
            "feature_gates": sorted(gates),
        }

    def members(self, doc, kind, data, path, gates, visiting):
        keys = []
        if kind == "trait":
            keys = data["items"]
        elif kind == "enum":
            keys = data["variants"]
        elif kind == "union":
            keys = data["fields"]
        elif kind in ("struct", "variant") and isinstance(data["kind"], dict):
            layout, fields = next(iter(data["kind"].items()))
            keys = fields if layout == "tuple" else fields["fields"]
        for key in keys:
            if key is None:
                continue
            child = doc.items[key]
            if kind in ("trait", "enum", "variant") or child["visibility"] == "public":
                position = "export" if kind == "enum" else "member"
                self.visit(doc, child, f"{path}::{child['name']}", gates, visiting, position=position)

        for key in data.get("impls", ()):
            entry = doc.items.get(key)
            if entry is None:
                continue
            impl = entry["inner"]["impl"]
            if impl["trait"] is not None:
                continue  # The raw JSON retains trait impls and their bounds.
            # The primitive reference page also lists specialized impls of
            # named types such as Pin<&T>. Those belong to the named type.
            if kind == "primitive" and "resolved_path" in impl["for"]:
                continue
            owner = path
            if kind == "primitive" and "raw_pointer" in impl["for"]:
                pointer = impl["for"]["raw_pointer"]
                owner = "<mut_ptr>" if pointer["is_mutable"] else "<const_ptr>"
            if kind == "trait":
                owner = "<dyn " + path + ">"
            for method in impl["items"]:
                child = doc.items[method]
                if child["visibility"] == "public":
                    # Rustc checks an inherent item's own stability on the
                    # public owner path. The impl may live behind another gate.
                    self.visit(doc, child, f"{owner}::{child['name']}", gates, visiting,
                               position="inherent")


def import_errors(rustc, target, directory, paths):
    probe = directory / "imports.rs"
    output = directory / "imports.rmeta"
    log = directory / "imports.stderr.jsonl"
    # Raw identifiers allow edition-2024 keywords such as std::try.
    probe.write_text("".join(
        "use ::" + "::".join(f"r#{part}" for part in path.split("::")) + " as _;\n"
        for path in paths
    ))
    env = os.environ.copy()
    env.pop("RUSTC_BOOTSTRAP", None)
    with log.open("w") as errors:
        result = subprocess.run(
            [*rustc, "--target", target, "--edition", "2024", "--crate-type", "lib",
             "--emit", "metadata", "--error-format", "json", "--cap-lints", "allow",
             "-o", output, probe], stderr=errors, env=env, check=False,
        )
    rejected = {}
    for line in log.read_text().splitlines():
        error = json.loads(line)
        if error["level"] != "error" or not error["spans"]:
            continue
        code = (error["code"] or {}).get("code")
        for span in error["spans"]:
            if span["is_primary"] and Path(span["file_name"]) == probe:
                rejected[paths[span["line_start"] - 1]] = code or error["message"]
    if result.returncode != 0 and (not rejected or "std" in rejected):
        raise RuntimeError(f"rustc could not check the export paths; see {log}")
    return rejected


def sha256(file):
    with file.open("rb") as source:
        return file_digest(source, "sha256").hexdigest()


def stable_entry(row):
    return ((not row["feature_gates"] or row.get("rustc_stable_import", False))
            and "rustc_import_error" not in row)


def snapshot(args, rustc, verbose, library, target):
    root = args.output.resolve()
    directory = root / target
    directory.mkdir(parents=True, exist_ok=True)
    build = root / "build"
    env = os.environ | {
        "RUSTC_BOOTSTRAP": "1",
        "RUSTFLAGS": "-Zforce-unstable-if-unmarked",
        "RUSTDOCFLAGS": (
            "-Zunstable-options --output-format=json --document-hidden-items "
            "-Zcrate-attr=feature(rustc_private)"
        ),
    }
    with (directory / "rustdoc.log").open("w") as log:
        subprocess.run(
            [args.cargo, f"+{args.toolchain}", "doc", "--offline", "--locked", "--no-deps",
             *[flag for name in CRATES for flag in ("-p", name)],
             "--features", "std/backtrace,std/panic-unwind", "--target", target,
             "--target-dir", build],
            cwd=library, env=env, stdout=log, stderr=subprocess.STDOUT, check=True,
        )
    files = {name: build / target / "doc" / f"{name}.json" for name in CRATES}
    surface = Surface({name: Rustdoc(file, target) for name, file in files.items()})
    rows = [surface.entries[key] for key in sorted(surface.entries)]
    # A stable declaration can authorize imports through an unstable module.
    # Check those paths with the compiler instead of inheriting the gate.
    exported = [row for row in rows if row["position"] == "export"
                and (not row["feature_gates"] or
                     (row["stability"] and row["stability"]["level"] != "unstable"))]
    paths = sorted({row["path"] for row in exported})
    rejected = import_errors(rustc, target, directory, paths)
    for row in exported:
        if row["feature_gates"] and row["path"] not in rejected:
            row["rustc_stable_import"] = True
    for row in rows:
        if row.get("rustc_stable_import", False):
            continue
        path = row["path"]
        if path in rejected:
            row["rustc_import_error"] = rejected[path]
        while "::" in path:
            path = path.rsplit("::", 1)[0]
            if path in rejected:
                row["rustc_import_error"] = rejected[path]
                break
    counts = Counter(
        "unstable" if row["feature_gates"] and not row.get("rustc_stable_import", False) else
        "rustc_rejected_path" if "rustc_import_error" in row else
        "stable"
        for row in rows
    )
    manifest = {
        "schema": 1,
        "rustc": verbose,
        "target": target,
        "rustdoc_format": RUSTDOC_FORMAT,
        "library_lock_sha256": sha256(library / "Cargo.lock"),
        "rustdoc": {name: {"file": str(file.relative_to(root)), "sha256": sha256(file)}
                    for name, file in files.items()},
        "counts": dict(counts),
        "unexpanded_reexports": sorted(surface.unexpanded),
        "entries": rows,
    }
    file = directory / "surface.json"
    file.write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"{target}: {dict(counts)}, {len(surface.unexpanded)} unexpanded re-exports")
    print(file)


def rustdoc_function_shape(item):
    _, function = item_kind(item)
    header, signature = function["header"], function["sig"]
    abi = header["abi"]
    if isinstance(abi, dict):
        name, options = next(iter(abi.items()))
        abi = options.strip('"') if name == "Other" else name + ("-unwind" if options["unwind"] else "")
    const_stability = item["const_stability"]
    return (
        len(signature["inputs"]),
        header["is_unsafe"],
        header["is_const"] and (not const_stability or const_stability["level"] != "unstable"),
        header["is_async"],
        signature["is_c_variadic"],
        abi.lower(),
    )


def load_rustdoc(manifest, snapshot_file):
    docs = {}
    for name, artifact in manifest["rustdoc"].items():
        file = snapshot_file.parent.parent / artifact["file"]
        if sha256(file) != artifact["sha256"]:
            raise ValueError(f"rustdoc JSON does not match the snapshot: {file}")
        docs[name] = Rustdoc(file, manifest["target"])
    return docs


def compare_function_shapes(manifest, snapshot_file, stable, flux):
    docs = load_rustdoc(manifest, snapshot_file)
    expected = {}
    for row in manifest["entries"]:
        if (row["kind"] != "function" or not stable_entry(row)
                or (row["path"], row["kind"], row["position"]) not in stable):
            continue
        name, index = row["rustdoc"]
        shape = rustdoc_function_shape(docs[name].items[index])
        expected.setdefault(row["path"], set()).add(shape)
    differences = []
    shape_count = 0
    for path, shapes in sorted(expected.items()):
        shape_count += len(shapes)
        actual = flux.get(path, set())
        if actual != shapes:
            differences.append({"path": path, "rustc": sorted(shapes), "flux": sorted(actual)})
    return {
        "fields": ["arity", "unsafe", "const", "async", "variadic", "abi"],
        "paths": len(expected),
        "shapes": shape_count,
        "paths_with_differences": len(differences),
        "differences": differences,
    }


def compare(args):
    manifest = json.loads(args.snapshot.read_bytes())
    if manifest["schema"] != 1:
        raise ValueError(f"unsupported surface schema in {args.snapshot}")
    flux = {}
    functions = {}
    with args.flux_surface.open() as source:
        target = source.readline().strip()
        for line in source:
            path, kind, *fields = line.rstrip("\n").split("\t")
            flux.setdefault(path, set()).add(kind)
            if args.signatures and kind == "function":
                if len(fields) != 6 or any(value not in ("true", "false") for value in fields[1:5]):
                    raise ValueError("the Flux inventory must include function signature fields")
                arity, unsafe, const, async_, variadic, abi = fields
                functions.setdefault(path, set()).add((
                    int(arity), unsafe == "true", const == "true", async_ == "true",
                    variadic == "true", abi.lower(),
                ))
    if target != manifest["target"]:
        raise ValueError(f"cannot compare Flux target {target} to {manifest['target']}")
    stable = {
        (row["path"], row["kind"], row["position"])
        for row in manifest["entries"]
        if stable_entry(row)
        and row["position"] != "primitive"
    }
    missing = []
    totals = {}
    for path, kind, position in sorted(stable):
        module = path.split("::")[1] if path.startswith("std::") else path.split("::")[0]
        if path.startswith("<dyn std::"):
            module = path.split("::")[1]
        counts = totals.setdefault(module, {"present": 0, "missing": 0})
        kinds = flux.get(path, set())
        # Flux models primitive exports such as std::primitive::i32 as aliases.
        present = kind in kinds or (kind == "primitive" and "type_alias" in kinds)
        if present:
            counts["present"] += 1
        else:
            counts["missing"] += 1
            missing.append({
                "path": path, "kind": kind, "position": position, "flux_kinds": sorted(kinds),
            })
    result = {
        "target": target,
        "stable_paths": len(stable),
        "present": len(stable) - len(missing),
        "missing": len(missing),
        "by_module": totals,
        "missing_paths": missing,
    }
    if args.signatures:
        comparison = compare_function_shapes(manifest, args.snapshot, stable, functions)
        result["function_shapes"] = comparison
        print(f"{comparison['paths_with_differences']}/{comparison['paths']} function paths differ")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(f"{target}: {len(stable) - len(missing)}/{len(stable)} stable paths present")
    print(args.output.resolve())


def probe_type(ty, public_path, substitutions):
    tag, value = next(iter(ty.items()))
    match tag:
        case "resolved_path":
            return probe_path(value, public_path, substitutions)
        case "primitive":
            return value
        case "generic":
            return substitutions.get(value)
        case "borrowed_ref" | "raw_pointer":
            element = probe_type(value["type"], public_path, substitutions)
            if element is None:
                return None
            if tag == "borrowed_ref":
                prefix = "&'static mut " if value["is_mutable"] else "&'static "
            else:
                prefix = "*mut " if value["is_mutable"] else "*const "
            return prefix + element
        case "slice":
            element = probe_type(value, public_path, substitutions)
            return f"[{element}]" if element is not None else None
        case "array":
            element = probe_type(value["type"], public_path, substitutions)
            length = substitutions.get(value["len"], value["len"])
            return f"[{element}; {length}]" if element is not None and length.isdecimal() else None
        case "tuple":
            elements = [probe_type(t, public_path, substitutions) for t in value]
            if any(element is None for element in elements):
                return None
            return "(" + ", ".join(elements) + ("," if len(elements) == 1 else "") + ")"
    return None


def probe_path(value, public_path, substitutions):
    path = public_path(value["id"])
    if path is None or value["args"] is None:
        return path
    args = value["args"].get("angle_bracketed")
    if args is None or args["constraints"]:
        return None
    rendered = []
    defaulted = []
    for arg in args["args"]:
        kind, value = next(iter(arg.items()))
        defaulted.append(kind == "type" and "generic" in value
                         and value["generic"] in substitutions
                         and substitutions[value["generic"]] is None)
        match kind:
            case "type":
                rendered.append(probe_type(value, public_path, substitutions))
            case "lifetime":
                rendered.append("'static")
            case "const":
                expr = value["expr"]
                result = substitutions.get(expr, expr)
                rendered.append(result if result.isdecimal() else None)
            case _:
                return None
    while defaulted and defaulted[-1]:
        defaulted.pop()
        rendered.pop()
    if not all(rendered):
        return None
    return f"{path}<{', '.join(rendered)}>" if rendered else path


def public_entries(manifest):
    rows = (row for row in manifest["entries"] if stable_entry(row))
    return sorted(rows, key=lambda row: (
        row["path"].startswith("std::prelude::"), len(row["path"]), row["path"],
    ))


def public_types(rows, docs):
    paths = {}
    nominal = set()
    for row in rows:
        if row["kind"] not in {"struct", "enum", "union", "trait", "type_alias"}:
            continue
        name, item_id = row["rustdoc"]
        definition = docs[name].paths.get(item_id)
        if definition is not None:
            paths.setdefault(tuple(definition["path"]), row["path"])
            if row["kind"] in {"struct", "enum", "union"}:
                nominal.add((name, item_id))
    return paths, nominal


def lookup_public_type(doc, paths, id_):
    definition = doc.paths.get(id_)
    return paths.get(tuple(definition["path"])) if definition is not None else None


def probe_substitutions(generics):
    substitutions = {}
    for param in generics["params"]:
        if "type" in param["kind"]:
            substitutions[param["name"]] = "i32"
        elif "const" in param["kind"]:
            substitutions[param["name"]] = "2"
    return substitutions


def allocator_parameters(generics, doc):
    def bounded_by_allocator(bounds):
        for bound in bounds:
            if "trait_bound" in bound:
                trait = doc.paths.get(bound["trait_bound"]["trait"]["id"])
                if trait and trait["path"] == ["core", "alloc", "Allocator"]:
                    return True
        return False

    result = {
        param["name"] for param in generics["params"]
        if bounded_by_allocator(param["kind"].get("type", {}).get("bounds", ()))
    }
    for where in generics.get("where_predicates", ()):
        if bound := where.get("bound_predicate"):
            if "generic" in bound["type"] and bounded_by_allocator(bound["bounds"]):
                result.add(bound["type"]["generic"])
    return result


def trait_probes(manifest, docs, *, negative=False):
    paths, nominal = public_types(public_entries(manifest), docs)
    # Rustdoc indexes primitive implementations directly on their pages.
    subjects = {(name, index) for name, doc in docs.items()
                for index, item in doc.items.items() if item_kind(item)[0] == "primitive"}
    subjects |= nominal

    candidates = set()
    for name, item_id in subjects:
        doc = docs[name]

        def public_path(id_):
            return lookup_public_type(doc, paths, id_)

        _, item = item_kind(doc.items[item_id])
        for impl_id in item["impls"]:
            declaration = doc.items[impl_id]
            _, impl = item_kind(declaration)
            if (impl["trait"] is None or impl["is_negative"] != negative or
                    impl["blanket_impl"] is not None or unstable(declaration)):
                continue
            generics = impl["generics"]
            substitutions = probe_substitutions(generics)
            allocators = allocator_parameters(generics, doc)
            variants = [substitutions]
            if allocators:
                # Omitting a trailing allocator lets stable Rust select its
                # default without naming an unstable allocator type.
                variants.append(substitutions | dict.fromkeys(allocators))
            for arguments in variants:
                ty = probe_type(impl["for"], public_path, arguments)
                trait = probe_path(impl["trait"], public_path, arguments)
                if ty and trait and (negative or trait != "std::marker::Sized"):
                    candidates.add((ty, trait))
    return sorted(candidates)


def function_probes(manifest, docs):
    rows = public_entries(manifest)
    paths, _ = public_types(rows, docs)
    owners = {}
    for name, doc in docs.items():
        for item in doc.items.values():
            kind, impl = item_kind(item)
            if kind == "impl" and impl["trait"] is None:
                owners.update({(name, index): impl for index in impl["items"]})
    candidates = set()
    for row in rows:
        if row["kind"] != "function" or row["position"] not in {"export", "inherent"}:
            continue
        name, index = row["rustdoc"]
        doc = docs[name]
        item = doc.items[index]
        _, function = item_kind(item)
        _, _, _, is_async, variadic, abi = rustdoc_function_shape(item)
        if is_async or variadic or abi != "rust":
            continue

        def public_path(id_):
            return lookup_public_type(doc, paths, id_)

        path = row["path"]
        prefix, method = path.rsplit("::", 1)
        substitutions = {}
        if impl := owners.get((name, index)):
            substitutions = probe_substitutions(impl["generics"])
            owner = probe_type(impl["for"], public_path, substitutions)
            if owner is not None:
                substitutions["Self"] = owner
                # Preserve each public alias when qualifying a nominal type.
                if prefix.startswith("<"):
                    path = f"<{owner}>::{method}"
                elif "<" in owner:
                    owner_args = owner[owner.index("<"):]
                    path = f"<{prefix}{owner_args}>::{method}"
        if "Self" not in substitutions:
            substitutions["Self"] = prefix
            if prefix.startswith("<"):
                primitive = re.fullmatch(r"<(i\d+|u\d+|isize|usize|f32|f64|char|bool|str)>", prefix)
                if primitive is None:
                    continue
                substitutions["Self"] = primitive[1]
                path = f"{primitive[1]}::{method}"

        samples = probe_substitutions(function["generics"])
        if samples and not any(param["kind"].get("type", {}).get("is_synthetic")
                               for param in function["generics"]["params"]):
            path += f"::<{', '.join(samples.values())}>"
        substitutions.update(samples)
        signature = function["sig"]
        inputs = [probe_type(ty, public_path, substitutions) for _, ty in signature["inputs"]]
        result = probe_type(signature["output"], public_path, substitutions) if signature["output"] else "()"
        if result is not None and all(ty is not None for ty in inputs):
            # Even a safe #[target_feature] function needs an unsafe pointer.
            candidates.add((path, f"unsafe fn({', '.join(inputs)}) -> {result}"))
    return sorted(candidates)


def write_trait_probes(source, proofs):
    with source.open("w") as file:
        file.write('#![crate_type = "lib"]\n#![allow(deprecated, drop_bounds)]\n')
        for index, (ty, trait) in enumerate(proofs):
            file.write(f"pub fn check_{index}() {{ fn proof<T: ?Sized + {trait}>() {{}} "
                       f"proof::<{ty}>(); }}\n")


def write_negative_trait_probes(source, proofs):
    with source.open("w") as file:
        file.write('#![crate_type = "lib"]\n#![allow(deprecated, non_local_definitions)]\n')
        for index, (ty, trait) in enumerate(proofs):
            # The marker type can be inferred only when the unconditional
            # implementation is the single applicable one.
            file.write(f"pub fn check_{index}() {{ trait Test<A> {{ fn proof() {{}} }} "
                       f"impl<T: ?Sized> Test<()> for T {{}} "
                       f"impl<T: ?Sized + {trait}> Test<u8> for T {{}} "
                       f"<{ty} as Test<_>>::proof(); }}\n")


def write_function_probes(source, proofs):
    with source.open("w") as file:
        file.write('#![crate_type = "lib"]\n#![allow(deprecated)]\n')
        for index, (path, signature) in enumerate(proofs):
            file.write(f"pub fn check_{index}() {{ let _: {signature} = {path}; }}\n")


def probe_toolchain_matches(snapshot, native, target):
    def compiler(lines):
        return [line for line in lines.splitlines() if not line.startswith("host: ")]

    return (f"host: {target}" in native.splitlines()
            and compiler(snapshot) == compiler(native))


def check_probes(args, collect, write, filename, keys, description):
    manifest = json.loads(args.snapshot.read_bytes())
    rustc = ["rustc", f"+{args.toolchain}"]
    verbose = subprocess.check_output([*rustc, "-vV"], text=True).strip()
    target = manifest["target"]
    if manifest["schema"] != 1 or not probe_toolchain_matches(manifest["rustc"], verbose, target):
        raise ValueError("probes require the snapshot's rustc version and native target")
    directory = args.output.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    candidates = collect(manifest, load_rustdoc(manifest, args.snapshot))
    all_source = directory / "candidates.rs"
    accepted = directory / "rustc_accepted.rs"
    write(all_source, candidates)
    env = os.environ.copy()
    env.pop("RUSTC_BOOTSTRAP", None)

    def run_rustc(source):
        result = subprocess.run(
            [*rustc, "--edition=2024", "--emit=metadata", "--error-format=json",
             "-o", str(source.with_suffix(".rmeta")), str(source)],
            stderr=subprocess.PIPE, text=True, env=env,
        )
        source.with_suffix(".rustc.log").write_text(result.stderr)
        return result

    initial = run_rustc(all_source)
    rejected = set()
    for line in initial.stderr.splitlines():
        diagnostic = json.loads(line)
        if diagnostic.get("level") == "error":
            rejected.update(span["line_start"] - 3 for span in diagnostic.get("spans", ())
                            if span["is_primary"] and span["file_name"] == str(all_source))
    if initial.returncode and not any(0 <= index < len(candidates) for index in rejected):
        raise ValueError(f"rustc failed without a probe diagnostic: {all_source.with_suffix('.rustc.log')}")
    proofs = [proof for index, proof in enumerate(candidates) if index not in rejected]
    write(accepted, proofs)
    if run_rustc(accepted).returncode:
        raise ValueError(f"rustc rejected the filtered probes: {accepted.with_suffix('.rustc.log')}")

    result = subprocess.run([str(args.flux.resolve()), "mir", str(accepted)],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    log = directory / "flux.log"
    log.write_text(result.stderr)
    pattern = re.compile(rf"^{re.escape(str(accepted))}:(\d+):\d+: error: (.*)$")
    differences = {}
    for line in result.stderr.splitlines():
        if match := pattern.fullmatch(line):
            index = int(match[1]) - 3
            if 0 <= index < len(proofs):
                differences.setdefault(index, []).append(match[2])
    if result.returncode and not differences:
        raise ValueError(f"Flux failed without a probe diagnostic: {log}")
    summary = {
        "target": target, "candidates": len(candidates), "rustc_accepted": len(proofs),
        "flux_accepted": len(proofs) - len(differences),
        "differences": [{**dict(zip(keys, proofs[i], strict=True)), "diagnostics": diagnostics}
                        for i, diagnostics in sorted(differences.items())],
    }
    report = directory / filename
    report.write_text(json.dumps(summary, indent=2) + "\n")
    print(f"{target}: Flux accepts {summary['flux_accepted']}/{len(proofs)} rustc-accepted {description}")
    print(report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    capture = commands.add_parser("snapshot", help="capture rustdoc JSON and check import paths")
    capture.add_argument("--toolchain", default="stable")
    capture.add_argument("--cargo", default="cargo")
    capture.add_argument("--target", action="append")
    capture.add_argument("--output", type=Path, required=True)
    diff = commands.add_parser("compare", help="compare with the flux-hir std_api example")
    diff.add_argument("--snapshot", type=Path, required=True)
    diff.add_argument("--flux-surface", type=Path, required=True)
    diff.add_argument("--output", type=Path, required=True)
    diff.add_argument("--signatures", action="store_true", help="compare function declaration shapes")
    traits = commands.add_parser("probe-traits", help="type-check concrete trait implementations")
    traits.add_argument("--negative", action="store_true", help="check types for absence of listed traits")
    functions = commands.add_parser("probe-functions", help="type-check concrete function signatures")
    for probe in (traits, functions):
        probe.add_argument("--snapshot", type=Path, required=True)
        probe.add_argument("--flux", type=Path, required=True, help="native fluxc executable")
        probe.add_argument("--toolchain", default="stable")
        probe.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "compare":
        compare(args)
        return
    if args.command == "probe-traits":
        if args.negative:
            check_probes(args, lambda m, d: trait_probes(m, d, negative=True), write_negative_trait_probes,
                         "negative-traits.json", ("type", "trait"), "negative trait checks")
        else:
            check_probes(args, trait_probes, write_trait_probes, "traits.json", ("type", "trait"), "trait obligations")
        return
    if args.command == "probe-functions":
        check_probes(args, function_probes, write_function_probes, "functions.json", ("path", "signature"),
                     "function type checks")
        return
    rustc = ["rustc", f"+{args.toolchain}"]
    verbose = subprocess.check_output([*rustc, "-vV"], text=True).strip()
    host = next(line.removeprefix("host: ") for line in verbose.splitlines() if line.startswith("host: "))
    sysroot = Path(subprocess.check_output([*rustc, "--print", "sysroot"], text=True).strip())
    library = sysroot / "lib/rustlib/src/rust/library"
    if not (library / "Cargo.lock").is_file():
        parser.error(f"rust-src is required for {args.toolchain}")
    for target in args.target or [host]:
        snapshot(args, rustc, verbose, library, target)


if __name__ == "__main__":
    main()
