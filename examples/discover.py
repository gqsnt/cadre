"""Find possible unregistered Cadre implementations in selected workspace apps."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
TRAITS = {
    "Service": ("service", "cadre/src/service.rs"),
    "Job": ("job", "cadre-jobs/src/job.rs"),
    "Routine": ("routine", "cadre-jobs/src/routine.rs"),
    "Limit": ("limit", "cadre-jobs/src/admission.rs"),
    "Database": ("database", "cadre-data/src/database.rs"),
    "HttpExtension": ("http_extension", "cadre/src/blueprint.rs"),
    "IdentityLoader": ("auth", "cadre-data/src/auth_store.rs"),
}
KINDS = {kind for kind, _ in TRAITS.values()} | {"provided", "routes", "catalog"}
IDENT = r"[A-Za-z_][A-Za-z_0-9]*"
TYPE = rf"{IDENT}(?:::{IDENT})+"


def inventory(tree):
    if not isinstance(tree, dict) or not isinstance(tree.get("nodes"), list):
        raise ValueError("expected describe --tree --json nodes")
    if "edges" in tree and not isinstance(tree["edges"], list):
        raise ValueError("invalid inventory edges")
    keys = Counter()
    for node in tree["nodes"]:
        if not isinstance(node, dict) or not all(
            isinstance(node.get(k), str) and node[k].strip() for k in ("kind", "rust_type")
        ):
            raise ValueError("invalid inventory node")
        kind, name = node["kind"], node["rust_type"]
        if kind not in KINDS:
            raise ValueError("unknown inventory kind")
        if kind == "auth":
            managed = re.fullmatch(rf"cadre_data::auth_store::ManagedAuth<({TYPE})>", name)
            if not managed:
                continue
            name = managed[1]
        keys["service" if kind == "provided" else kind, name] += 1
    return keys


def resolve_hover(hover):
    if not hover:
        return None
    content = hover["contents"]
    if isinstance(content, dict):
        content = content["value"]
    lines = content.strip().splitlines()
    if len(lines) < 2:
        return None
    declaration = next((line.strip() for line in lines[1:] if line.strip()), "")
    match = re.fullmatch(
        rf"(?:pub(?:\(crate\))? )?(?:struct|enum) ({IDENT})(?:;| \{{.*|\(.*\);?)?", declaration
    )
    if match and re.fullmatch(rf"{IDENT}(?:::{IDENT})*", lines[0]):
        return f"{lines[0]}::{match[1]}"
    return None


def compare(keys, candidates):
    counts = Counter((c["kind"], c["rust_type"]) for c in candidates)
    rows = []
    for candidate in sorted(candidates, key=lambda c: (c["path"], c["line"], c["kind"])):
        key = candidate["kind"], candidate["rust_type"]
        if (not key[1] or not re.fullmatch(TYPE, key[1])
                or counts[key] > 1 or keys[key] > 1):
            status = "unresolved"
        else:
            status = "matched" if key in keys else "possibly_absent"
        rows.append(dict(candidate, status=status))
    return {
        "counts": {s: sum(c["status"] == s for c in rows)
                   for s in ("matched", "possibly_absent", "unresolved")},
        "candidates": rows,
    }


class Analyzer:
    def __init__(self, process):
        self.process = process
        self.sequence = 0
        self.ready = False

    def send(self, **fields):
        data = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
        self.process.stdin.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
        self.process.stdin.flush()

    def receive(self):
        headers = {}
        while True:
            line = self.process.stdout.readline()
            if not line:
                raise RuntimeError("rust-analyzer closed the connection")
            if line == b"\r\n":
                break
            key, value = line.split(b":", 1)
            headers[key.lower()] = value
        event = json.loads(self.process.stdout.read(int(headers[b"content-length"])))
        if event.get("method") == "experimental/serverStatus":
            status = event["params"]
            if status["health"] == "error":
                raise RuntimeError("rust-analyzer failed to load workspace")
            self.ready = status["quiescent"]
        if "method" in event and "id" in event:
            self.send(id=event["id"], result=None)
        return event

    def request(self, method, params):
        self.sequence += 1
        self.send(id=self.sequence, method=method, params=params)
        while True:
            event = self.receive()
            if "method" not in event and event.get("id") == self.sequence:
                if "error" in event:
                    raise RuntimeError(f"rust-analyzer failed {method}")
                return event["result"]

    def initialize(self):
        self.request("initialize", {
            "processId": os.getpid(), "rootUri": ROOT.as_uri(),
            "workspaceFolders": [{"name": "cadre", "uri": ROOT.as_uri()}],
            "capabilities": {
                "experimental": {"serverStatusNotification": True},
                "textDocument": {
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": True},
                    "hover": {"contentFormat": ["plaintext"]},
                },
            },
            "initializationOptions": {
                "cargo": {"buildScripts": {"enable": False}, "allTargets": False},
                "cfg": {"setTest": False},
                "checkOnSave": False, "procMacro": {"enable": False},
            },
        })
        self.send(method="initialized", params={})
        while not self.ready:
            self.receive()

    def implementations(self, trait, source):
        document = {"uri": (ROOT / "crates" / source).as_uri()}
        symbols = self.request("textDocument/documentSymbol", {"textDocument": document})
        matches = [s for s in symbols or [] if s["name"] == trait]
        if len(matches) != 1:
            raise RuntimeError(f"cannot locate trait {trait}")
        locations = self.request("textDocument/implementation", {
            "textDocument": document, "position": matches[0]["selectionRange"]["start"],
        })
        if not locations:
            raise RuntimeError(f"no analyzer results for {trait}")
        return locations

    def candidates(self, roots):
        seen = set()
        for trait, (kind, source) in TRAITS.items():
            for location in self.implementations(trait, source):
                uri = location["uri"]
                path = Path(unquote(urlsplit(uri).path)).resolve()
                if not any(path.is_relative_to(root) for root in roots):
                    continue
                position = location["range"]["start"]
                key = (kind, path, position["line"], position["character"])
                if key in seen:
                    continue
                seen.add(key)
                hover = self.request("textDocument/hover", {
                    "textDocument": {"uri": uri}, "position": position,
                })
                yield {"path": path.relative_to(ROOT).as_posix(), "line": position["line"] + 1,
                       "kind": kind, "rust_type": resolve_hover(hover)}


def expired(*_):
    raise TimeoutError


def discover(roots, timeout):
    env = dict(os.environ, CARGO_NET_OFFLINE="true")
    version = subprocess.check_output(
        ["rust-analyzer", "--version"], env=env, cwd=ROOT, timeout=min(10, timeout),
        text=True, stderr=subprocess.DEVNULL,
    )
    if not version.startswith("rust-analyzer 1.100.1 "):
        raise RuntimeError("requires rust-analyzer 1.100.1")
    with subprocess.Popen(
        ["rust-analyzer"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, env=env, cwd=ROOT, start_new_session=True,
    ) as process:
        previous = signal.signal(signal.SIGALRM, expired)
        signal.alarm(timeout)
        try:
            server = Analyzer(process)
            server.initialize()
            rows = list(server.candidates(roots))
            server.request("shutdown", None)
            server.send(method="exit")
            if process.wait():
                raise RuntimeError("rust-analyzer exited unsuccessfully")
            return rows
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, previous)
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="cargo run --offline -p dispatch -- describe --tree --json | "
               "python3 -B examples/discover.py --app examples/dispatch",
    )
    parser.add_argument("--app", action="append", required=True, help="package directory (repeatable)")
    parser.add_argument("--tree", "--inventory", default="-",
                        help="describe --tree --json file (default stdin)")
    parser.add_argument("--json", action="store_true", help="emit JSON hints")
    parser.add_argument("--timeout", type=int, default=90, help="analyzer timeout in seconds")
    args = parser.parse_args()
    roots = set()
    for app in args.app:
        package = (ROOT / app).resolve()
        src = (package / "src").resolve()
        if (not package.is_relative_to(ROOT) or not src.is_relative_to(package)
                or not src.is_dir() or not (package / "Cargo.toml").is_file()):
            parser.error("--app must select a workspace package with src/")
        roots.add(src)
    if not 1 <= args.timeout <= 3600:
        parser.error("--timeout must be between 1 and 3600")
    try:
        tree = json.load(sys.stdin) if args.tree == "-" else json.loads(Path(args.tree).read_text())
        keys = inventory(tree)
        report = compare(keys, discover(roots, args.timeout))
    except RuntimeError as exc:
        parser.error(str(exc))
    except (TimeoutError, subprocess.TimeoutExpired):
        parser.error("rust-analyzer timed out")
    except (OSError, subprocess.SubprocessError):
        parser.error("cannot read inventory or run local rust-analyzer")
    except (ValueError, KeyError, TypeError, AttributeError):
        parser.error("invalid describe --tree --json or analyzer response")
    if args.json:
        print(json.dumps(report, sort_keys=True))
    else:
        print(" ".join(f"{key}={value}" for key, value in report["counts"].items()))
        for row in report["candidates"]:
            print(f'{row["path"]}:{row["line"]} {row["kind"]} '
                  f'{row["rust_type"] or "?"} {row["status"]}')


if __name__ == "__main__":
    main()
