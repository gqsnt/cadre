"""Offline comparison tests. No analyzer or Cargo process is needed."""

import unittest

from discover import compare, inventory, resolve_hover


NAME = "dispatch::services::Sink"


def candidate(name=NAME, kind="service", line=10):
    return {"rust_type": name, "kind": kind, "line": line, "path": "fixtures/dispatch/src/lib.rs"}


class DiscoveryTests(unittest.TestCase):
    def status(self, nodes, row=None):
        keys = inventory({"nodes": nodes, "edges": []})
        return compare(keys, [row or candidate()])["candidates"][0]["status"]

    def test_missing_and_wrong_kind(self):
        self.assertEqual(self.status([]), "possibly_absent")
        self.assertEqual(self.status([candidate(kind="job")]), "possibly_absent")

    def test_same_leaf_is_insufficient(self):
        self.assertEqual(self.status([candidate("dispatch::other::Sink")]), "possibly_absent")

    def test_provided_and_registered(self):
        for kind in ("provided", "service"):
            self.assertEqual(self.status([candidate(kind=kind)]), "matched")
        for kind in ("job", "routine", "http_extension", "database", "limit"):
            row = candidate(kind=kind)
            self.assertEqual(self.status([row], row), "matched")

    def test_managed_loader(self):
        node = candidate(f"cadre_data::auth_store::ManagedAuth<{NAME}>", "auth")
        self.assertEqual(self.status([node], candidate(kind="auth")), "matched")

    def test_duplicates_and_unresolved(self):
        for name in (None, "Sink", "dispatch::Sink<T>"):
            self.assertEqual(self.status([], candidate(name)), "unresolved")
        self.assertEqual(self.status([candidate(), candidate()]), "unresolved")
        report = compare(inventory({"nodes": []}), [candidate(line=20), candidate()])
        self.assertEqual(report["counts"]["unresolved"], 2)
        self.assertEqual([row["line"] for row in report["candidates"]], [10, 20])

    def test_plaintext_hover(self):
        def resolve(decl):
            return resolve_hover({"contents": {"kind": "plaintext",
                                               "value": "dispatch::services\n\n" + decl}})

        for declaration in ("struct Sink", "pub struct Sink {\n    field: u8,\n}", "struct Sink(u8)"):
            self.assertEqual(resolve(declaration), NAME)
        for declaration in ("struct Sink<T>", "type Sink = Other", "impl Service for Sink"):
            self.assertIsNone(resolve(declaration))
        self.assertIsNone(resolve_hover(None))
        self.assertIsNone(resolve_hover({"contents": "struct Sink"}))

    def test_malformed_inventory(self):
        for tree in ([], {}, {"nodes": {}}, {"nodes": [None]}, {"nodes": [], "edges": {}},
                     {"nodes": [{"kind": "job"}]}, {"nodes": [candidate(42)]},
                     {"nodes": [candidate(kind="unknown")]}):
            with self.subTest(tree=tree), self.assertRaises(ValueError):
                inventory(tree)


if __name__ == "__main__":
    unittest.main()
