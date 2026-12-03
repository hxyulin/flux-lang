import unittest
from types import SimpleNamespace

from std_api import (
    Surface, function_probes, probe_toolchain_matches, rustdoc_function_shape, stable_entry,
    trait_probes,
)


class SurfaceTests(unittest.TestCase):
    def test_native_probes_can_use_a_snapshot_captured_from_another_host(self):
        linux = "x86_64-unknown-linux-gnu"
        snapshot = "rustc 1.100.0\nhost: aarch64-apple-darwin\ncommit-hash: f00d"
        native = snapshot.replace("aarch64-apple-darwin", linux)
        self.assertTrue(probe_toolchain_matches(snapshot, native, linux))
        self.assertFalse(probe_toolchain_matches(snapshot, snapshot, linux))
        self.assertFalse(probe_toolchain_matches(snapshot, native.replace("f00d", "abcd"), linux))

    def test_stable_import_can_cross_an_unstable_module(self):
        row = {"feature_gates": ["unstable_module"]}
        self.assertFalse(stable_entry(row))
        self.assertTrue(stable_entry(row | {"rustc_stable_import": True}))
        self.assertFalse(stable_entry(row | {"rustc_import_error": "E0658"}))

    def test_primitive_page_excludes_specialized_named_type_impl(self):
        surface = Surface.__new__(Surface)
        surface.entries = {}
        surface.unexpanded = set()
        doc = SimpleNamespace(name="core", items={
            1: {"stability": {"level": "unstable", "feature": "unstable_impl"}, "inner": {"impl": {
                "trait": None, "for": {"resolved_path": {"path": "Pin"}}, "items": [2],
            }}},
            2: {"id": 2, "name": "get_ref", "visibility": "public", "inner": "function",
                "stability": None, "const_stability": None, "deprecation": None},
        })
        surface.members(doc, "primitive", {"impls": [1]}, "<reference>", set(), set())
        self.assertEqual(surface.entries, {})

        surface.members(doc, "struct", {"kind": "unit", "impls": [1]}, "std::pin::Pin", set(), set())
        self.assertEqual([row["path"] for row in surface.entries.values()], ["std::pin::Pin::get_ref"])
        self.assertTrue(all(stable_entry(row) for row in surface.entries.values()))

    def test_function_shape_checks_stable_const_and_foreign_abi(self):
        header = {"is_const": True, "is_unsafe": True, "is_async": False,
                  "abi": {"C": {"unwind": True}}}
        item = {"const_stability": {"level": "unstable"}, "inner": {"function": {
            "header": header, "sig": {"inputs": [["self", {}]], "is_c_variadic": True},
        }}}
        self.assertEqual(rustdoc_function_shape(item), (1, True, False, False, True, "c-unwind"))
        header["abi"] = {"Other": '"rust-call"'}
        item["const_stability"] = {"level": {"stable": {"since": "1.0.0"}}}
        self.assertEqual(rustdoc_function_shape(item), (1, True, True, False, True, "rust-call"))

    def test_trait_probes_render_concrete_implementations(self):
        trait = {"id": 2, "args": {"angle_bracketed": {"args": [{"type": {
            "borrowed_ref": {"is_mutable": False, "type": {"generic": "T"}},
        }}], "constraints": []}}}
        ty = {"resolved_path": {"id": 1, "args": {"angle_bracketed": {"args": [
            {"type": {"generic": "T"}}, {"const": {"expr": "N"}},
        ], "constraints": []}}}}
        impl = {"trait": trait, "is_negative": False, "blanket_impl": None, "for": ty,
                "generics": {"params": [{"name": "T", "kind": {"type": {}}},
                                        {"name": "N", "kind": {"const": {}}}]}}
        doc = SimpleNamespace(
            paths={1: {"path": ["core", "array", "IntoIter"]}, 2: {"path": ["core", "iter", "Sum"]}},
            items={1: {"inner": {"struct": {"impls": [3, 4]}}},
                   3: {"stability": None, "inner": {"impl": impl}},
                   4: {"stability": None, "inner": {"impl": impl | {"is_negative": True}}}},
        )
        manifest = {"entries": [
            {"path": "std::array::IntoIter", "kind": "struct", "rustdoc": ["core", 1], "feature_gates": []},
            {"path": "std::iter::Sum", "kind": "trait", "rustdoc": ["core", 2], "feature_gates": []},
        ]}
        self.assertEqual(trait_probes(manifest, {"core": doc}), [
            ("std::array::IntoIter<i32, 2>", "std::iter::Sum<&'static i32>"),
        ])
        self.assertEqual(trait_probes(manifest, {"core": doc}, negative=True), [
            ("std::array::IntoIter<i32, 2>", "std::iter::Sum<&'static i32>"),
        ])

    def test_trait_probes_use_the_default_allocator(self):
        allocator = {"trait_bound": {"trait": {"id": 3}}}
        impl = {
            "trait": {"id": 2, "args": None},
            "is_negative": False,
            "blanket_impl": None,
            "for": {"resolved_path": {"id": 1, "args": {"angle_bracketed": {
                "args": [{"type": {"primitive": "u8"}}, {"type": {"generic": "A"}}],
                "constraints": [],
            }}}},
            "generics": {"params": [{"name": "A", "kind": {"type": {"bounds": [allocator]}}}]},
        }
        doc = SimpleNamespace(
            paths={1: {"path": ["alloc", "collections", "VecDeque"]},
                   2: {"path": ["alloc", "io", "Read"]},
                   3: {"path": ["core", "alloc", "Allocator"]}},
            items={1: {"inner": {"struct": {"impls": [4]}}},
                   4: {"stability": None, "inner": {"impl": impl}}},
        )
        manifest = {"entries": [
            {"path": "std::collections::VecDeque", "kind": "struct",
             "rustdoc": ["alloc", 1], "feature_gates": []},
            {"path": "std::io::Read", "kind": "trait",
             "rustdoc": ["alloc", 2], "feature_gates": []},
        ]}
        self.assertEqual(trait_probes(manifest, {"alloc": doc}), [
            ("std::collections::VecDeque<u8, i32>", "std::io::Read"),
            ("std::collections::VecDeque<u8>", "std::io::Read"),
        ])

    def test_function_probes_preserve_distinct_input_and_output_types(self):
        def ty(index):
            return {"resolved_path": {"id": index, "args": None}}

        function = {
            "header": {"is_unsafe": False, "is_const": False, "is_async": False, "abi": "Rust"},
            "sig": {"inputs": [["value", ty(1)]], "output": ty(2), "is_c_variadic": False},
            "generics": {"params": []},
        }
        doc = SimpleNamespace(
            paths={1: {"path": ["core", "arch", "Unsigned"]}, 2: {"path": ["core", "arch", "Signed"]}},
            items={3: {"inner": {"function": function}, "const_stability": None}},
        )
        manifest = {"entries": [
            {"path": "std::arch::Unsigned", "kind": "struct", "rustdoc": ["core", 1], "feature_gates": []},
            {"path": "std::arch::Signed", "kind": "struct", "rustdoc": ["core", 2], "feature_gates": []},
            {"path": "std::arch::counts", "kind": "function", "position": "export",
             "rustdoc": ["core", 3], "feature_gates": []},
        ]}
        self.assertEqual(function_probes(manifest, {"core": doc}), [
            ("std::arch::counts", "unsafe fn(std::arch::Unsigned) -> std::arch::Signed"),
        ])

    def test_function_probes_substitute_generic_inherent_receivers(self):
        type_arg = {"type": {"generic": "T"}}
        owner = {"resolved_path": {"id": 1, "args": {
            "angle_bracketed": {"args": [type_arg], "constraints": []},
        }}}
        function = {
            "header": {"is_unsafe": False, "is_const": False, "is_async": False, "abi": "Rust"},
            "sig": {"inputs": [["self", {"generic": "Self"}]],
                    "output": {"generic": "U"}, "is_c_variadic": False},
            "generics": {"params": [{"name": "U", "kind": {"type": {}}}]},
        }
        impl = {"trait": None, "items": [3], "for": owner,
                "generics": {"params": [{"name": "T", "kind": {"type": {}}}]}}
        doc = SimpleNamespace(
            paths={1: {"path": ["core", "example", "Owner"]}},
            items={2: {"inner": {"impl": impl}},
                   3: {"inner": {"function": function}, "const_stability": None}},
        )
        manifest = {"entries": [
            {"path": "std::example::Owner", "kind": "struct", "rustdoc": ["core", 1], "feature_gates": []},
            {"path": "std::example::Owner::convert", "kind": "function", "position": "inherent",
             "rustdoc": ["core", 3], "feature_gates": []},
        ]}
        self.assertEqual(function_probes(manifest, {"core": doc}), [
            ("<std::example::Owner<i32>>::convert::<i32>", "unsafe fn(std::example::Owner<i32>) -> i32"),
        ])
