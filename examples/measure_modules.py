"""Opt-in downstream Cadre builder checks. See docs/dependency-checks.md."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
from statistics import median
import subprocess
import tempfile
from time import perf_counter

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target" / "measure-modules"


def workspace(path):
    shutil.copyfile(ROOT / "Cargo.lock", path / "Cargo.lock")
    (path / "Cargo.toml").write_text(
        '[workspace]\nresolver = "3"\nmembers = ["domains", "client"]\n'
    )
    for name in ("domains", "client"):
        package = path / name
        (package / "src").mkdir(parents=True)
        cadre = os.path.relpath(ROOT / "crates/cadre", package.resolve())
        manifest = f"""[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
cadre = {{ path = {json.dumps(cadre)} }}
"""
        if name == "client":
            manifest += 'domains = { path = "../domains" }\n'
        (package / "Cargo.toml").write_text(manifest)
        (package / "src/lib.rs").touch()


def cargo(path, timeout, *args, domain_edit=False):
    start = perf_counter()
    with subprocess.Popen(
        ["cargo", *args, "--offline"], cwd=path, start_new_session=True,
        env=dict(os.environ, CARGO_TARGET_DIR=str(TARGET / "build"), CARGO_INCREMENTAL="1"),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    ) as process:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except (KeyboardInterrupt, subprocess.TimeoutExpired) as exc:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.communicate()
            if isinstance(exc, KeyboardInterrupt):
                raise
            return {"status": "timeout", "seconds": timeout}
        elapsed = perf_counter() - start
    if process.returncode == 0:
        if args[:3] == ("check", "-p", "client"):
            rebuilt = {
                event["target"]["name"] for event in map(json.loads, stdout.splitlines())
                if event["reason"] == "compiler-artifact" and not event["fresh"]
            }
            if "client" not in rebuilt:
                return {"status": "client_not_recompiled"}
            if ("domains" in rebuilt) != domain_edit:
                return {"status": "unexpected_domain_rebuild_state"}
        return {"status": "ok", "seconds": elapsed}
    return diagnostic(stdout, stderr, process.returncode)


def diagnostic(stdout, stderr, exit_code):
    errors = []
    for line in stdout.splitlines():
        event = json.loads(line)
        if event.get("reason") == "compiler-message" and event["message"]["level"] == "error":
            errors.append(event["message"])
    rendered = "".join(error["rendered"] or "" for error in errors)
    cargo_error = stderr.decode(errors="replace")
    raw = rendered or cargo_error
    overflow = re.search("overflow|recursion limit", raw, re.IGNORECASE)
    result = {
        "status": "overflow" if overflow else "error",
        "exit_code": exit_code,
        "lines": len(raw.splitlines()),
        "bytes": len(raw.encode()),
        "codes": [(error["code"] or {}).get("code") for error in errors],
    }
    if errors:
        first = errors[0]
        result["message"] = re.sub(r"/\S+", "<path>", first["message"])[:240]
        for span in first["spans"]:
            if span["is_primary"]:
                result["location"] = f'{Path(span["file_name"]).name}:{span["line_start"]}'
                break
    else:
        result["message"] = "Cargo failed without a rustc error"
        for marker in ("no matching package", "failed to download", "failed to select",
                       "No space left", "SIGKILL", "SIGSEGV", "could not compile"):
            if marker in cargo_error:
                result["message"] = marker
                break
    return result


ROUTES = """use cadre::prelude::*;

pub struct Routes(Scope);
impl Default for Routes {
    fn default() -> Self { Self(Scope::root()) }
}
impl TypedRouteTree for Routes {
    type Needs = cadre::Nil;
    fn root_scope(&self) -> &Scope { &self.0 }
    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router
    }
}
"""


def domain_source(size, edit=False):
    parts = [ROUTES]
    half = (size + 1) // 2
    for i in range(size):
        provider = f"S{i - half}"
        inputs = "()" if i < half else f"Service<{provider}>"
        derives = "Clone, Debug" if edit and i == 0 else "Clone"
        parts.append(f"""
#[derive({derives})]
pub struct S{i};
impl define::Service for S{i} {{
    type Inputs = {inputs};
    fn boot(_: Self::Inputs) -> Result<Self> {{ Ok(Self) }}
}}
""")
    for start in range(0, size, 10):
        for omit in ([False, True] if start == 0 else [False]):
            name = "missing" if omit else f"install_{start}"
            calls = "".join(
                f"                .service::<$crate::S{i}>()\n"
                for i in range(start + int(omit), min(start + 10, size))
            )
            parts.append(f"""
#[macro_export]
macro_rules! {name} {{
    ($app:expr) => {{
        ($app).domain("Group{start}", |app| {{
            app
{calls}        }})
    }};
}}
""")
            module = "Missing" if omit else f"Group{start}"
            members = "".join(
                f"Service<S{i}>, " for i in range(start + int(omit), min(start + 10, size))
            )
            parts.append(f"""
pub struct {module};
impl define::Module for {module} {{
    type Registrations = ({members});
}}
""")
    return "".join(parts)


def client_source(size, mode, omit=False, edit=False):
    lines = []
    if mode == "plan":
        lines.append("use cadre::prelude::*;")
    start = "cadre::app!()" if mode == "plan" else "cadre::app!().into_builder()"
    lines.extend([
        "pub fn build() -> cadre::App {",
        f"    let app = {start};",
        "    let app = app.database::<cadre::PrimaryDb>(cadre::Schema::sqlite(",
        "        cadre::toasty::ModelSet::new,",
        "        cadre::MigrationSet::new(&[]),",
        "    ));",
    ])
    if mode == "flat":
        lines.append("    let app = app")
        for i in range(int(omit), size):
            lines.append(f"        .service::<domains::S{i}>()")
        lines[-1] += ";"
    elif mode in ("named", "plan"):
        for i in range(0, size, 10):
            name = "Missing" if omit and i == 0 else f"Group{i}"
            lines.append(f"    let app = app.module::<domains::{name}>();")
    else:
        for i in range(0, size, 10):
            name = "missing" if omit and i == 0 else f"install_{i}"
            lines.append(f"    let app = domains::{name}!(app);")
    if edit:
        lines.append("    let app = app.provide(42_u32);")
    lines.extend(["    app.routes::<domains::Routes>()", "}", ""])
    return "\n".join(lines)


def measure(path, size, mode, repeats, timeout):
    client = path / "client/src/lib.rs"
    domains = path / "domains/src/lib.rs"
    original = domains.read_text()
    edited = domain_source(size, edit=True)
    samples = {"fresh": [], "incremental": [], "domain_edit": []}
    result = {"mode": mode, "samples_seconds": samples, "status": "ok"}

    def check(domain_edit=False, **options):
        if not domain_edit:
            client.write_text(client_source(size, mode, **options))
        return cargo(path, timeout, "check", "-p", "client", "--message-format=json",
                     domain_edit=domain_edit)

    for _ in range(repeats):
        clean = cargo(path, timeout, "clean", "-p", "client")
        if clean["status"] != "ok":
            result.update(status="clean_failed", failure=clean)
            break
        for phase in ("fresh", "incremental", "reset_client", "domain_edit", "reset_domain"):
            if phase in ("domain_edit", "reset_domain"):
                domains.write_text(edited if phase == "domain_edit" else original)
                run = check(domain_edit=True)
            else:
                run = check(edit=phase == "incremental")
            if run["status"] != "ok":
                result.update(status=run["status"], phase=phase, failure=run)
                break
            if phase in samples:
                samples[phase].append(run["seconds"])
        if result["status"] != "ok":
            break
    result["median_seconds"] = {
        phase: median(values) for phase, values in samples.items() if len(values) == repeats
    }
    if domains.read_text() != original:
        domains.write_text(original)
        cargo(path, timeout, "check", "-p", "domains", "--message-format=json")
    missing = check(omit=True)
    owner = f"S{(size + 1) // 2}"
    missing.update(expected_owner=owner, expected_key="S0")
    if (missing["status"] == "error" and missing.get("codes") == ["E0277"]
            and missing.get("message") == f"missing service `S0` required by `{owner}`"
            and missing["lines"] <= 32 and missing["bytes"] <= 1900):
        missing["status"] = "expected_error"
    elif result["status"] == "ok":
        result["status"] = "unexpected_diagnostic"
    result["missing"] = missing
    return result


def benchmark(args):
    toolchain = subprocess.check_output(
        ["rustc", "-V"], text=True, timeout=10, stderr=subprocess.DEVNULL
    ).strip()
    if not toolchain.startswith("rustc 1.100.1 "):
        raise ValueError("requires rustc 1.100.1")
    report = {
        "toolchain": toolchain, "repeats": args.repeats, "timeout_seconds": args.timeout,
        "scope": "cargo check with warm dependencies, domain library warm except domain_edit",
        "successful_sizes": [], "failed_sizes": [], "results": [],
    }
    TARGET.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        path = Path(tmp)
        workspace(path)
        for size in args.sizes:
            (path / "domains/src/lib.rs").write_text(domain_source(size))
            warm = cargo(path, args.timeout, "check", "-p", "domains", "--message-format=json")
            entry = {"size": size, "warmup": warm}
            success = warm["status"] == "ok"
            if success:
                entry["modes"] = [
                    measure(path, size, mode, args.repeats, args.timeout)
                    for mode in ("flat", "grouped", "named", "plan")
                ]
                success = all(mode["status"] == "ok" for mode in entry["modes"])
            report["successful_sizes" if success else "failed_sizes"].append(size)
            report["results"].append(entry)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", nargs="+", type=int, default=[20, 100, 300])
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=300, help="seconds per Cargo command")
    parser.add_argument("--json", action="store_true", help="compact JSON instead of indented JSON")
    args = parser.parse_args()
    if min(args.sizes) < 2 or min(args.timeout, args.repeats) < 1:
        parser.error("sizes must be >= 2 and timeout and repeats positive")
    try:
        report = benchmark(args)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(json.dumps({"error": str(exc) if type(exc) is ValueError else type(exc).__name__}))
        return 2
    print(json.dumps(report, indent=None if args.json else 2))
    return int(bool(report["failed_sizes"]))


if __name__ == "__main__":
    raise SystemExit(main())
