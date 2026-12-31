"""Writes licenses/RUST-CRATES.txt: every Rust library inside the Windows exe, with its licence and
the notices that came with it. Run it from the project's folder after changing Cargo.lock:

    python tools/licenses.py            # writes the file
    python tools/licenses.py --check    # fails if it's out of date
"""
import json, pathlib, subprocess, sys

TARGET = "x86_64-pc-windows-gnu"
OUT = pathlib.Path("licenses/RUST-CRATES.txt")
NAMES = ("license", "licence", "copying", "notice", "unlicense", "copyright")


def run(*args):
    return subprocess.run(["cargo", *args], check=True, capture_output=True, text=True, encoding="utf-8").stdout


meta = json.loads(run("metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET))
tree = run("tree", "-e", "normal", "--target", TARGET, "--prefix", "none", "-f", "{p}", "--locked")
used = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
texts, lines = {}, []
for p in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
    if (p["name"], "v" + p["version"]) not in used or not p["source"]:
        continue
    folder = pathlib.Path(p["manifest_path"]).parent
    # Licences in the package's own folder, or in one called LICENSES.
    files = [f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(NAMES)]
    files += [f for d in folder.iterdir() if d.is_dir() and d.name.lower() in ("licenses", "license") for f in d.iterdir() if f.is_file()]
    marks = []
    for f in sorted(files, key=lambda f: f.name):
        text = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
        if text and f.suffix.lower() not in (".rs", ".py", ".html", ".spdx"):
            marks.append(texts.setdefault(text, len(texts) + 1))
    who = "; ".join(a.split(" <")[0] for a in p["authors"])
    at = p["repository"] or f"https://crates.io/crates/{p['name']}"
    lines.append(f"{p['name']} {p['version']}\n    {p['license'] or 'see its text'}\n    {at}" + (f"\n    By {who}" if who else "")
                 + (f"\n    Texts: {', '.join(map(str, sorted(set(marks))))}" if marks else ""))
head = f"""The Rust libraries inside TeleMusic for PC ({len(lines)} of them), from https://crates.io.
Where a library offers a choice of licences that includes one compatible with GPL-3.0-only, that one
is taken; Slint is used under GPL-3.0-only. The numbers point to the texts further down, as they came
with each library. The source of every one, at this version, is on crates.io.
Written by tools/licenses.py from Cargo.lock.
"""
rule = "=" * 100
all_text = head + "\n" + "\n\n".join(lines) + "".join(f"\n\n{rule}\nText {n}\n{rule}\n{t}" for t, n in texts.items()) + "\n"
if "--check" in sys.argv:
    sys.exit(0 if OUT.read_bytes() == all_text.encode() else "licenses/RUST-CRATES.txt is out of date: run python tools/licenses.py")
OUT.write_bytes(all_text.encode())
missing = [l.split("\n")[0] for l in lines if "Texts:" not in l]
print(len(lines), "libraries,", len(texts), "texts; without a text of their own:", ", ".join(missing))
