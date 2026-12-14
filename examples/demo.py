"""Run one of the nine sites on disposable local data, including its workers."""

import argparse
from contextlib import contextmanager, ExitStack
import fcntl
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess as sp
import tempfile
import time
import tomllib
from urllib.parse import urljoin, urlsplit
from urllib.request import urlopen


EXAMPLES = Path(__file__).resolve().parent
APPS = {
    "starter": "starter-kit",
    "atelier": "atelier",
    "gazette": "gazette",
    "commons": "commons",
    "borrow": "borrow",
    "onsale": "onsale",
    "beacon": "beacon",
    "forge": "forge",
    "dispatch": "dispatch-next",
}
PG = Path(os.environ.get("PG18_BIN", "/usr/lib/postgresql/18/bin"))


def run(*cmd, **kwargs):
    return sp.run(cmd, check=True, **kwargs)


@contextmanager
def postgres(path):
    """Use a private Unix socket. Neither credentials nor a running server are needed."""
    if not (PG / "initdb").exists():
        raise SystemExit("Set PG18_BIN to the PostgreSQL 18 binary directory")
    data = path / "data"
    run(PG / "initdb", "-D", data, "-U", "postgres", "-A", "trust", "--no-sync",
        stdout=sp.DEVNULL)
    ctl = [PG / "pg_ctl", "-D", data, "-w", "-s"]
    run(*ctl, "start", "-l", path / "pg.log", "-o", f"-h '' -k {path} -F")
    try:
        yield
    finally:
        run(*ctl, "stop", "-m", "fast")


def configure(source, path, stack):
    text = (source / "cadre.toml").read_text()
    doc = tomllib.loads(text)
    bind = doc["server"]["bind"]
    if (doc["app"]["profile"] != "development"
            or not bind.startswith("127.0.0.1:")
            or doc["app"]["public_origin"] != "http://" + bind):
        raise ValueError("The demo requires a loopback development config")
    # Fail before seeding if a different server would answer the probes.
    with socket.socket() as test:
        test.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            test.bind(("127.0.0.1", int(bind.split(":")[1])))
        except OSError as error:
            raise SystemExit(f"Cannot start {source.name} at {bind}. {error}") from None
    databases = doc["databases"]
    if any("url" in db for db in databases.values()):
        stack.enter_context(postgres(path))
    for name, db in databases.items():
        if not name.isidentifier():
            raise ValueError(f"Expected a simple demo database name, got {name!r}")
        if "url" in db:
            run(PG / "createdb", "-h", path, "-U", "postgres", name)
            value = f"postgresql:///{name}?host={path}&user=postgres"
            text = text.replace(db["url"], value, 1)
        else:
            value = str(path / f"{name}.db")
            text = text.replace(db["path"], value, 1)
        actual = tomllib.loads(text)["databases"][name]
        if actual.get("url", actual.get("path")) != value:
            raise ValueError(f"Could not isolate database {name}")
    # Scripts and HTTP boot separately. Share a fresh development key for this run.
    if "secrets" not in doc:
        text += f'\n[secrets]\nmaster_key = "{secrets.token_hex(32)}"\n'
    mail = doc.get("services", {}).get("mail", {})
    if mail.get("mailbox_path"):
        mailbox = mail["mailbox_path"]
        text = text.replace(mailbox, str(path / Path(mailbox).name), 1)
    config = path / "cadre.toml"
    config.write_text(text)
    return config, doc["app"]["public_origin"]


def binaries(package):
    built = {}
    output = sp.check_output(
        ["cargo", "build", "--locked", "--offline", "-p", package, "--bins",
         "--message-format=json-render-diagnostics"], cwd=EXAMPLES.parent)
    for line in output.splitlines():
        item = json.loads(line)
        if item.get("executable"):
            built[item["target"]["name"]] = Path(item["executable"])
    return built


def seed_command(package, built):
    if package == "starter-kit":
        return []
    if package == "beacon":
        return [built["beacon-demo"], "seed"]
    for name in (package + "-seed", "seed"):
        if name in built:
            return [built[name]]
    raise ValueError(f"Missing seed for {package}")


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.css = []

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if tag == "link" and fields.get("rel") == "stylesheet":
            self.css.append(fields["href"])


def smoke(origin):
    with urlopen(origin, timeout=10) as response:
        if response.headers.get_content_type() != "text/html":
            raise ValueError(f"{origin} did not serve HTML")
        page = Page()
        page.feed(response.read().decode())
        base = response.url
    if not page.css:
        raise ValueError(f"{origin} did not link a stylesheet")
    for href in page.css:
        url = urljoin(base, href)
        if urlsplit(url).netloc != urlsplit(origin).netloc:
            raise ValueError(f"Nonlocal stylesheet {url}")
        with urlopen(url, timeout=5) as response:
            if response.headers.get_content_type() != "text/css" or not response.read().strip():
                raise ValueError(f"Invalid stylesheet {url}")


def inventory(app, launch):
    plan = json.loads(sp.check_output([app, "describe", "--json"], **launch))
    routes = [(r["method"], r["path"]) for r in plan["routes"]]
    required = {("GET", path) for path in ("/", "/readyz", "/livez")}
    if missing := required.difference(routes):
        raise ValueError(f"{app.name} is missing {missing}")
    if len(set(routes)) != len(routes):
        raise ValueError(f"{app.name} lists duplicate routes")
    return len(routes)


def demo(name, check):
    package = APPS[name]
    with ExitStack() as stack:
        # Concurrent checks could otherwise both see an available port and
        # accidentally check the first server to finish booting.
        source = EXAMPLES / package
        lock = stack.enter_context((source / "cadre.toml").open())
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise SystemExit(f"A demo of {name} is already running") from None
        built = binaries(package)
        path = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="cadre-", dir="/tmp")))
        config, origin = configure(source, path, stack)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("CADRE_", "PG"))}
        env["CADRE_CONFIG"] = str(config)
        launch = dict(cwd=path, env=env)
        app = built[package]
        if check:
            count = inventory(app, launch)
        run(app, "migrate", **launch)
        seed = seed_command(package, built)
        if seed:
            run(*seed, **launch)
        run(app, "check", **launch)
        server = sp.Popen([app, "serve"], start_new_session=True, **launch)
        try:
            for _ in range(150):
                if server.poll() is not None:
                    raise RuntimeError(f"{package} exited during startup")
                try:
                    with urlopen(origin + "/readyz", timeout=1):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise RuntimeError(f"{package} did not become ready")
            if check:
                if server.poll() is not None:
                    raise RuntimeError(f"{package} exited before checking its homepage")
                smoke(origin)
                if server.poll() is not None:
                    raise RuntimeError(f"{package} exited while checking its homepage")
                print(f"PASS  {name:9}  {origin}  {count} routes, HTML and CSS", flush=True)
            else:
                print(f"\n{name.title()} is ready at {origin}\n"
                      f"Temporary data lives in {path}\n"
                      f"For commands in a second shell run   export CADRE_CONFIG={config}\n"
                      "Press Ctrl+C to stop and discard the demo data.\n", flush=True)
                if package == "starter-kit":
                    print(f"Read the latest confirmation or reset link with\n"
                          f"{built['starter-kit-mailbox']} --path {path}/starter_kit_mailbox.jsonl "
                          "--latest --links", flush=True)
                if server.wait():
                    raise RuntimeError(f"{package} stopped unexpectedly")
        finally:
            if server.poll() is None:
                server.send_signal(signal.SIGINT)
                try:
                    server.wait(timeout=40)
                except sp.TimeoutExpired:
                    server.kill()
                    server.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", choices=[*APPS, "all"])
    parser.add_argument("--check", action="store_true", help="check HTML and CSS, then exit")
    args = parser.parse_args()
    if args.app == "all" and not args.check:
        parser.error("Use all with --check to test the sites in sequence")
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        for app_name in APPS if args.app == "all" else [args.app]:
            demo(app_name, args.check)
    except KeyboardInterrupt:
        pass
