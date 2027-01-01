#!/usr/bin/env python3
"""Writes the licences of the Rust libraries in the mobile apps, which the apps
show. Run it after the dependencies of crates/mobile-core changed."""
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
APPS = {
    "aarch64-linux-android": ROOT / "mobile/android/app/src/main/assets/licenses/rust.txt",
    "aarch64-apple-ios": ROOT / "mobile/ios/SSHRemote/Licenses/rust.txt",
}
MPL = "Mozilla Public License 2.0（https://mozilla.org/MPL/2.0/），未修改，源代码：{url}"


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout


def linked_packages(target):
    """Third-party packages that end up in the library, without build tools."""
    tree = cargo("tree", "--locked", "-p", "sshr-mobile-core", "--target", target, "-e", "normal,no-proc-macro",
                 "--prefix", "none", "--format", "{p}")
    used = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", target))
    packages = [p for p in metadata["packages"] if p["source"] and (p["name"], "v" + p["version"]) in used]
    return sorted(packages, key=lambda p: (p["name"], p["version"]))


def files(package, pattern):
    directory = pathlib.Path(package["manifest_path"]).parent
    return [f.read_text(errors="replace").strip() for f in sorted(directory.iterdir()) if f.is_file() and re.match(pattern, f.name, re.I)]


def write(target, out):
    """Returns the packages without a licence text."""
    apache, texts, missing = [], {}, []
    for package in linked_packages(target):
        name = f"{package['name']} {package['version']}"
        licence = package["license"] or ""
        if "Apache-2.0" in licence and " AND " not in licence:
            apache.append(name)
            found = files(package, r"NOTICE")
        else:
            found = files(package, r"(LICEN[CS]E|COPYING|NOTICE)")
            if not found and licence == "MPL-2.0":
                found = [MPL.format(url=package["repository"])]
            if not found:
                missing.append(f"{name} ({licence})")
        for text in found:
            texts.setdefault(text, []).append(f"{name}（{licence}）")
    parts = ["Rust 库", "按 Apache License 2.0 使用：" + "、".join(apache)]
    for text, names in texts.items():
        parts += ["、".join(names), text]
    out.write_text("\n\n".join(parts) + "\n")
    print(f"{out.relative_to(ROOT)}: {len(apache)} Apache, {len(texts)} other texts", file=sys.stderr)
    return missing


def main():
    missing = [package for target, out in APPS.items() for package in write(target, out)]
    if missing:
        sys.exit("no licence file, add the text by hand: " + ", ".join(missing))


main()
