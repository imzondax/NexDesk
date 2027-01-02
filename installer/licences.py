# NexDesk, ZNDX Software
"""Collects the licence texts of every package in nexdesk.exe. Usage: licences.py <output file>"""
import json, pathlib, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"


def run(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout


used = {tuple(line.split()[:2]) for line in run(
    "tree", "-p", "nexdesk-app", "-e", "normal", "--target", TARGET, "--prefix", "none", "--format", "{p}").splitlines()}
packages = [p for p in json.loads(run("metadata", "--format-version", "1"))["packages"]
            if (p["name"], "v" + p["version"]) in used and p["source"]]
texts, missing = {}, []
for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
    label = f"{package['name']} {package['version']}  ({package['license'] or 'see text'})"
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in [*folder.iterdir(), *folder.glob("LICENSES/*")] if f.is_file()
                   and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "LICENSEREF")))
    if not files:
        missing.append(f"{label}\n    {package['repository'] or ''}\n    {', '.join(package['authors'])}")
    for file in files:
        texts.setdefault(file.read_text(encoding="utf-8", errors="replace").strip(), []).append(label)
line = "=" * 78
parts = ["NexDesk uses these open-source packages."]
parts += [f"{line}\n" + "\n".join(dict.fromkeys(labels)) + f"\n{line}\n\n{text}" for text, labels in texts.items()]
if missing:
    parts.append(f"{line}\nPackages published without a licence file\n{line}\n\n" + "\n".join(missing))
pathlib.Path(sys.argv[1]).write_text("\n\n".join(parts) + "\n", encoding="utf-8")
print(f"{len(packages)} packages, {len(texts)} texts, {len(missing)} without a file:")
print("\n".join(m.splitlines()[0] for m in missing))
