#!/usr/bin/env python3
"""Package Unfalter release archives, CycloneDX SBOMs, and SHA-256 manifests,
and verify checksums plus an offline install/run/uninstall roundtrip."""

import argparse
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def generate_sbom(target: str, version: str, out_path: pathlib.Path) -> None:
    cmd = [
        "cargo",
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--filter-platform",
        target,
    ]
    raw = subprocess.check_output(cmd, cwd=REPO_ROOT)
    meta = json.loads(raw.decode("utf-8"))
    components = []
    dependencies = []
    resolve_nodes = {
        node["id"]: node for node in meta.get("resolve", {}).get("nodes", [])
    }

    for pkg in sorted(meta.get("packages", []), key=lambda p: (p["name"], p["version"])):
        pkg_id = pkg["id"]
        if pkg_id not in resolve_nodes:
            continue
        purl = f"pkg:cargo/{pkg['name']}@{pkg['version']}"
        comp = {
            "type": "application" if pkg["name"] == "unfalter-cli" else "library",
            "bom-ref": purl,
            "name": pkg["name"],
            "version": pkg["version"],
            "purl": purl,
        }
        if pkg.get("license"):
            comp["licenses"] = [{"expression": pkg["license"]}]
        components.append(comp)

        deps = []
        for dep_id in resolve_nodes[pkg_id].get("dependencies", []):
            dep_pkg = next(
                (p for p in meta["packages"] if p["id"] == dep_id), None
            )
            if dep_pkg is not None:
                deps.append(f"pkg:cargo/{dep_pkg['name']}@{dep_pkg['version']}")
        dependencies.append({"ref": purl, "dependsOn": sorted(set(deps))})

    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "name": "unfalter",
                "version": version,
                "licenses": [{"expression": "GPL-3.0-or-later"}],
            },
            "properties": [
                {"name": "unfalter:target", "value": target},
                {"name": "unfalter:binary-signing", "value": "unsigned"},
            ],
        },
        "components": components,
        "dependencies": dependencies,
    }
    out_path.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")


def collect_bundle_files(binary: pathlib.Path) -> list[tuple[pathlib.Path, str]]:
    files: list[tuple[pathlib.Path, str]] = [(binary, binary.name)]
    for rel in [
        "LICENSE",
        "README.md",
        "SECURITY.md",
        "docs/compatibility-matrix.md",
        "docs/json-reference.md",
        "docs/install-and-uninstall.md",
        "docs/sample-report.html",
    ]:
        src = REPO_ROOT / rel
        if not src.is_file():
            raise FileNotFoundError(f"missing required package file: {src}")
        files.append((src, rel))
    return files


def build_archive(
    target: str, version: str, binary: pathlib.Path, out_dir: pathlib.Path
) -> pathlib.Path:
    prefix = f"unfalter-{version}-{target}"
    bundle_files = collect_bundle_files(binary)
    if "windows" in target:
        archive = out_dir / f"{prefix}.zip"
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            for src, rel in bundle_files:
                zf.write(src, arcname=f"{prefix}/{rel}")
    else:
        archive = out_dir / f"{prefix}.tar.gz"
        with tarfile.open(archive, "w:gz") as tf:
            for src, rel in bundle_files:
                tf.add(src, arcname=f"{prefix}/{rel}")
    return archive


def write_checksums(out_dir: pathlib.Path) -> pathlib.Path:
    sums_path = out_dir / "SHA256SUMS"
    lines = []
    for item in sorted(out_dir.iterdir(), key=lambda p: p.name):
        if item.is_file() and item.name != "SHA256SUMS":
            lines.append(f"{sha256_file(item)}  {item.name}")
    sums_path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    return sums_path


def verify_checksums(sums_path: pathlib.Path) -> None:
    out_dir = sums_path.parent
    entries = [
        line.strip()
        for line in sums_path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    if not entries:
        raise ValueError("SHA256SUMS is empty")
    for line in entries:
        expected, filename = line.split(None, 1)
        target = out_dir / filename.strip()
        actual = sha256_file(target)
        if actual != expected:
            raise ValueError(
                f"checksum mismatch for {filename}: expected {expected}, got {actual}"
            )


def verify_sbom(sbom_path: pathlib.Path) -> None:
    sbom = json.loads(sbom_path.read_text(encoding="utf-8"))
    if sbom.get("bomFormat") != "CycloneDX" or sbom.get("specVersion") != "1.5":
        raise ValueError("invalid CycloneDX header")
    names = {comp["name"] for comp in sbom.get("components", [])}
    for required in ("unfalter-core", "unfalter-cli", "rusqlite"):
        if required not in names:
            raise ValueError(f"SBOM missing required component: {required}")


def verify_offline_report(document: str) -> None:
    for required in (
        "<!doctype html>",
        "<h1>Unfalter Machine Check</h1>",
        "System volume available space",
        "default-src 'none'",
        "</html>",
    ):
        if required not in document:
            raise RuntimeError(f"offline report is missing {required}")


def verify_offline_install_uninstall(
    archive: pathlib.Path, binary_name: str
) -> None:
    with tempfile.TemporaryDirectory(prefix="unfalter-offline-pkg-") as tmp:
        tmp_path = pathlib.Path(tmp)
        install_root = tmp_path / "install"
        state_root = tmp_path / "state"
        install_root.mkdir()
        state_root.mkdir()

        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive, "r") as zf:
                zf.extractall(install_root)
        else:
            with tarfile.open(archive, "r:gz") as tf:
                tf.extractall(install_root)

        installed_bins = list(install_root.rglob(binary_name))
        if len(installed_bins) != 1:
            raise RuntimeError(
                f"expected 1 {binary_name} in extracted archive, found {installed_bins}"
            )
        exe = installed_bins[0]
        if os.name != "nt":
            exe.chmod(exe.stat().st_mode | 0o111)

        env = os.environ.copy()
        env["LOCALAPPDATA"] = str(state_root)
        env["XDG_STATE_HOME"] = str(state_root)

        def run(*args: str) -> str:
            return subprocess.check_output(
                [str(exe), *args], env=env, cwd=tmp_path, timeout=20
            ).decode("utf-8")

        commands = {
            line.split()[0]
            for line in run("--help").splitlines()
            if line.startswith("  ") and line.split()
        }
        unexpected = commands & {"plan", "apply", "undo", "recover"}
        if unexpected:
            raise RuntimeError(
                f"developer-only recovery commands in release binary: {sorted(unexpected)}"
            )
        for required_cmd in (
            "check",
            "watch",
            "collect",
            "calibrate",
            "benchmark",
            "status",
            "schedule",
            "report",
            "export",
        ):
            if required_cmd not in commands:
                raise RuntimeError(
                    f"missing expected CLI command {required_cmd!r} in --help: {sorted(commands)}"
                )

        check_json = json.loads(run("check", "--json"))
        if check_json.get("schema_version") != 1 or check_json.get("status") not in (
            "ok",
            "partial",
        ):
            raise RuntimeError("unexpected Machine Check response")
        if not any(
            item["metric_id"] == "volume.available_ratio" and item["quality"] == "VALID"
            for item in check_json["data"]["observations"]
        ):
            raise RuntimeError("Machine Check did not return valid system volume evidence")

        verify_offline_report(run("check", "--html"))
        status_json = json.loads(run("status", "--json"))
        if status_json.get("schema_version") != 1 or status_json["data"].get(
            "history_available"
        ) is not False:
            raise RuntimeError(f"unexpected status output: {status_json}")

        watch_proc = subprocess.run(
            [str(exe), "watch", "--duration", "1", "--json"],
            env=env,
            cwd=tmp_path,
            capture_output=True,
            text=True,
            timeout=20,
        )
        watch_lines = [line for line in watch_proc.stdout.splitlines() if line.strip()]
        if not watch_lines:
            raise RuntimeError(
                f"watch emitted no JSON lines (rc={watch_proc.returncode}): {watch_proc.stderr}"
            )
        watch_json = json.loads(watch_lines[0])
        if watch_json.get("schema_version") != 1:
            raise RuntimeError(f"unexpected watch schema_version: {watch_json}")
        if watch_proc.returncode == 0:
            if watch_json.get("status") != "ok" or watch_json["data"].get("quality") != "VALID":
                raise RuntimeError(f"unexpected watch response: {watch_json}")
            if watch_json["data"].get("metric_id") not in (
                "windows.memory.available_bytes",
                "linux.memory.psi.some.avg10",
            ):
                raise RuntimeError(f"unexpected watch metric_id: {watch_json}")
        elif watch_proc.returncode in (3, 4):
            if watch_json.get("status") != "error" or watch_json.get("error", {}).get(
                "code"
            ) not in ("PERMISSION_DENIED", "UNSUPPORTED"):
                raise RuntimeError(f"unexpected watch error response: {watch_json}")
        else:
            raise RuntimeError(
                f"watch failed with exit {watch_proc.returncode}: {watch_proc.stdout} {watch_proc.stderr}"
            )

        if any(state_root.iterdir()):
            raise RuntimeError("offline check/status/watch unexpectedly wrote state")

        collected = json.loads(run("collect", "--tier", "light", "--json"))
        exported = json.loads(run("export", "--json"))
        if exported["data"] != collected["data"]:
            raise RuntimeError("saved collection does not match the JSON export")
        report_path = tmp_path / "saved-report.html"
        run("report", "--output", str(report_path))
        report = report_path.read_text(encoding="utf-8")
        verify_offline_report(report)
        if f'<time datetime="{exported["data"]["sampled_at_utc"]}">' not in report:
            raise RuntimeError("saved report does not match the exported sample time")

        shutil.rmtree(install_root)
        if install_root.exists():
            raise RuntimeError("offline uninstall failed to remove install root")
        print("Verified CLI commands, Machine Check, watch, offline reports, history and uninstall")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True)
    parser.add_argument("--binary", required=True, type=pathlib.Path)
    parser.add_argument("--version", default="0.2.0")
    parser.add_argument("--out-dir", required=True, type=pathlib.Path)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        raise FileNotFoundError(f"binary not found: {binary}")

    args.out_dir.mkdir(parents=True, exist_ok=True)
    archive = build_archive(args.target, args.version, binary, args.out_dir)
    sbom = args.out_dir / f"unfalter-{args.version}-{args.target}.cdx.json"
    generate_sbom(args.target, args.version, sbom)
    sums = write_checksums(args.out_dir)

    if args.verify:
        verify_checksums(sums)
        verify_sbom(sbom)
        verify_offline_install_uninstall(archive, binary.name)
        print(f"Verified archive={archive.name}, sbom={sbom.name}, sums={sums.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
