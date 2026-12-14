"""Contract checks for the disposable example launcher. No Rust build required."""

import tempfile
import tomllib
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import patch, MagicMock

import demo


class DemoTests(unittest.TestCase):
    def test_second_launch_cannot_probe_the_first_server(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(demo, "EXAMPLES", Path(temp)):
            (Path(temp) / "atelier").mkdir()
            with (Path(temp) / "atelier" / "cadre.toml").open("w") as config, \
                    patch.object(demo, "binaries") as build:
                demo.fcntl.flock(config, demo.fcntl.LOCK_EX | demo.fcntl.LOCK_NB)
                with self.assertRaisesRegex(SystemExit, "already running"):
                    demo.demo("atelier", True)
                build.assert_not_called()

    def test_isolated_databases_and_distinct_origins(self):
        origins, cookies = set(), set()
        for package in demo.APPS.values():
            with self.subTest(package=package), ExitStack() as stack:
                path = Path(stack.enter_context(tempfile.TemporaryDirectory()))
                source = demo.EXAMPLES / package
                original = (source / "cadre.toml").read_text()
                with patch.object(demo, "postgres"), patch.object(demo, "run"), \
                        patch.object(demo.socket, "socket"):
                    config, origin = demo.configure(source, path, stack)
                self.assertEqual(original, (source / "cadre.toml").read_text())
                doc = tomllib.loads(config.read_text())
                self.assertEqual(config.parent, path)
                self.assertNotIn(origin, origins)
                origins.add(origin)
                cookie = doc["auth"]["cookie_base"]
                self.assertNotIn(cookie, cookies)
                cookies.add(cookie)
                for name, settings in doc["databases"].items():
                    if "path" in settings:
                        self.assertEqual(Path(settings["path"]).parent, path)
                    else:
                        self.assertEqual(settings["url"],
                                         f"postgresql:///{name}?host={path}&user=postgres")

    def test_refuse_production_before_seeding(self):
        with tempfile.TemporaryDirectory() as temp, ExitStack() as stack:
            path = Path(temp)
            (path / "cadre.toml").write_text(
                '[app]\nprofile="production"\n[server]\nbind="127.0.0.1:4100"\n')
            with self.assertRaisesRegex(ValueError, "development"):
                demo.configure(path, path, stack)

    def test_inventory_requires_health_endpoints_and_unique_routes(self):
        routes = [{"method": "GET", "path": p} for p in ("/", "/livez", "/readyz")]
        with patch.object(demo.sp, "check_output") as describe:
            describe.return_value = demo.json.dumps({"routes": routes})
            self.assertEqual(demo.inventory(Path("site"), {}), 3)
            for entries in (routes[:-1], routes + routes[:1]):
                describe.return_value = demo.json.dumps({"routes": entries})
                with self.assertRaises(ValueError):
                    demo.inventory(Path("site"), {})

    def test_css_is_required_and_must_be_local(self):
        page = MagicMock()
        page.__enter__.return_value = page
        page.url = "http://127.0.0.1:4100/login"
        page.headers.get_content_type.return_value = "text/html"
        for html in (b"<main />", b'<link rel="stylesheet" href="//other.invalid/style.css">'):
            page.read.return_value = html
            with patch.object(demo, "urlopen", return_value=page) as get:
                with self.assertRaises(ValueError):
                    demo.smoke("http://127.0.0.1:4100")
                self.assertEqual(get.call_count, 1)


if __name__ == "__main__":
    unittest.main()
