"""Package the native cstm binary, or assemble all five release targets."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import zipfile

TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
)
OUT = Path("target/dist")


def public_metadata(info):
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mode = 0o755 if info.name == "cstm" else 0o644
    return info


def archive(target):
    suffix = ".zip" if target.endswith("-msvc") else ".tar.gz"
    return OUT / f"cstm-{target}{suffix}"


def package(target, version):
    host = subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
    if f"host: {target}" not in host:
        raise SystemExit(f"Expected a native build for {target}")
    binary = "cstm.exe" if target.endswith("-msvc") else "cstm"
    files = [
        Path("target/release") / binary,
        Path("LICENSE-MIT"),
        Path("LICENSE-APACHE"),
    ]
    OUT.mkdir(parents=True, exist_ok=True)
    path = archive(target)
    with tempfile.TemporaryDirectory() as tmp:
        if path.suffix == ".zip":
            with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as out:
                for file in files:
                    out.write(file, file.name)
            with zipfile.ZipFile(path) as src:
                src.extract(binary, tmp)
        else:
            with tarfile.open(path, "w:gz") as out:
                for file in files:
                    out.add(file, file.name, filter=public_metadata)
            with tarfile.open(path) as src:
                src.extract(binary, tmp, filter="data")
        result = subprocess.check_output([Path(tmp) / binary, "--version"], text=True)
        if result.strip() != f"cstm {version}":
            raise SystemExit(f"Unexpected version in {path}: {result}")
    print(path)


def assemble(version):
    formula = Path(__file__).with_name("cstm.rb.in").read_text(encoding="utf-8")
    formula = formula.replace("@VERSION@", version)
    checksums = []
    for target in TARGETS:
        path = archive(target)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        checksums.append(f"{digest}  {path.name}\n")
        if path.suffix != ".zip":
            formula = formula.replace(f"@{target}@", digest)
    if "@" in formula:
        raise SystemExit("Unresolved Homebrew template field")
    (OUT / "SHA256SUMS").write_text("".join(checksums), encoding="ascii", newline="\n")
    (OUT / "cstm.rb").write_text(formula, encoding="utf-8", newline="\n")
    print(f"Prepared v{version} in {OUT}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task", choices=(*TARGETS, "assemble"))
    args = parser.parse_args()
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    )
    version = json.loads(metadata)["packages"][0]["version"]
    if args.task == "assemble":
        assemble(version)
    else:
        package(args.task, version)
