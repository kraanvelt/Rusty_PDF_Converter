"""Build a reproducible notice file from the locked Windows dependency graph.

Usage: python scripts/licenses.py [output-folder]
Requires Cargo, rustc and their already-fetched crates. No Python packages are
required. The source package license files are read only, never downloaded.
"""
import argparse
import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
NOTICE = "THIRD-PARTY-NOTICES.txt"
FILE_PREFIX = re.compile(
    r"^(?:(?:un)?licen[cs]e|copying|copyright|notice|authors|third[-_ ]party)(?:[.\- _]|$)",
    re.IGNORECASE,
)
# These subcrates omit their repository-root licences. The hashes cover
# the corresponding upstream LICENSE at the .cargo_vcs_info.json commit,
# normalized in the same way as source_files. Reuse only an exact match
# among the other locked packages and require review on version changes.
ROOT_LICENSES = {
    ("alloc-stdlib", "0.2.4"): (
        "https://github.com/dropbox/rust-alloc-no-stdlib/blob/ae42d22078b98549e987d2f03d12df7b984fde47/LICENSE",
        "6c91ec82929f91ffa341a9928e5c98b44767c6a1bb8d7789edad88d3fa5681af",
    ),
    ("wincode", "0.6.3"): (
        "https://github.com/anza-xyz/wincode/blob/06f83afe23d188780bc7212ed81270358019f125/LICENSE",
        "283ea6cc2997a1a70da0049e09adf9317bb60ca1b51279b65196b83a69e1996b",
    ),
}


def command(*args):
    return subprocess.check_output(args, cwd=PROJECT, encoding="utf-8").strip()


def runtime_packages():
    """Identify direct and transitive runtime crates, preserving version splits."""
    metadata = json.loads(command("cargo", "metadata", "--offline", "--locked",
                                  "--format-version", "1", "--filter-platform", TARGET))
    packages = {package["id"]: package for package in metadata["packages"]}
    root = metadata["resolve"]["root"]
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    direct = {dep["pkg"] for dep in nodes[root]["deps"]
              if any(edge["kind"] is None for edge in dep["dep_kinds"])}

    # Metadata alone may unify optional features enabled by build scripts.
    # cargo tree separates host and target features for this build profile.
    tree = command("cargo", "tree", "--offline", "--locked", "--target", TARGET,
                   "--edges", "normal,no-proc-macro", "--prefix", "none",
                   "--no-dedupe", "--format", "{p}")
    wanted = {tuple(line.split()[:2]) for line in tree.splitlines()}
    wanted.remove((packages[root]["name"], "v" + packages[root]["version"]))
    selected = [pkg for pkg in packages.values()
                if (pkg["name"], "v" + pkg["version"]) in wanted]
    if len(selected) != len(wanted):
        raise ValueError("The Cargo metadata and target dependency list disagree.")
    return sorted(selected, key=lambda p: (p["name"], p["version"])), direct


def package_url(package):
    """Distinguish the upstream Syntect commit from the older registry release."""
    source = package["source"] or ""
    if source.startswith("registry+"):
        return f"https://crates.io/crates/{package['name']}/{package['version']}"
    if package["name"] == "syntect":
        pin = re.fullmatch(r"git\+https://github\.com/trishume/syntect\.git\?rev=([a-f0-9]{40})#\1", source)
        if pin:
            return f"https://github.com/trishume/syntect/tree/{pin.group(1)}"
    raise ValueError(f"A non-registry dependency needs a source review: {package['name']}")


def source_files(package):
    """Pick up crate-level terms and source notices, excluding fixture licenses."""
    root = Path(package["manifest_path"]).parent.resolve()
    files = set()
    for item in root.iterdir():
        if item.is_file() and FILE_PREFIX.match(item.name):
            files.add(item)
        elif item.name.lower() in {"licenses", "licences"} and item.is_dir():
            files.update(f for f in item.rglob("*") if f.is_file())
    for name in ["vendor", "src"]:
        folder = root / name
        if folder.is_dir():
            files.update(f for f in folder.rglob("*")
                         if FILE_PREFIX.match(f.name) and f.is_file() and f.suffix != ".rs")
    if package["license_file"]:
        files.add(root / package["license_file"])
    if not files and (package["name"], package["version"]) not in ROOT_LICENSES:
        raise ValueError(f"Missing packaged license for {package['name']}")
    for path in sorted(files, key=lambda f: f.relative_to(root).as_posix().lower()):
        if not path.resolve().is_relative_to(root):
            raise ValueError(f"Unexpected license path for {package['name']}")
        content = path.read_text(encoding="utf-8-sig").strip()
        if not content or "\0" in content:
            raise ValueError(f"Invalid license file for {package['name']}")
        yield path.relative_to(root).as_posix(), content


def credits(package):
    # Some upstream MIT text files are generic. Preserve the library's own
    # file attribution (including SPDX) when it lives in the source header.
    if package["authors"]:
        yield "Package authors: " + ", ".join(package["authors"])
    for target in package["targets"]:
        if "lib" not in target["kind"]:
            continue
        with Path(target["src_path"]).open(encoding="utf-8") as f:
            header = f.read(2048).splitlines()[:16]
        for line in header:
            line = line.lstrip("/* ")
            if line.startswith(("Copyright ", "SPDX-FileCopyrightText:")):
                yield line.split(". See the")[0].rstrip(".") + "."


class PlainText(HTMLParser):
    """Retain the toolchain's own standard-library notice as readable text."""
    def __init__(self):
        super().__init__()
        self.output = []
        self.body = False

    def handle_starttag(self, tag, attrs):
        if tag == "body":
            self.body = True
        if tag in {"hr", "br"}:
            self.output.append("\n")

    def handle_endtag(self, tag):
        if tag == "body":
            self.body = False
        if tag in {"li", "p", "pre", "summary", "h1", "h2", "h3"}:
            self.output.append("\n")

    def handle_data(self, data):
        if self.body:
            self.output.append(data)


def rust_library():
    root = Path(command("rustc", "--print", "sysroot"))
    copyright_file = root / "share" / "doc" / "rust" / "COPYRIGHT-library.html"
    version = command("rustc", "--version").split()[1]
    if not copyright_file.is_file():
        return (f"Rust standard library {version}\n"
                "Copyright The Rust Project Developers. MIT OR Apache-2.0.\n"
                f"https://doc.rust-lang.org/{version}/copyright.html")
    parser = PlainText()
    parser.feed(copyright_file.read_text(encoding="utf-8"))
    parser.close()
    content = re.sub(r"\n[ \t]*\n(?:[ \t]*\n)+", "\n\n", "".join(parser.output))
    return f"Rust standard library {version}\n\n{content.strip()}"


def make_notices(packages, direct):
    index = []
    texts = {}
    notices = {p["id"]: list(source_files(p)) for p in packages}
    verified = {hashlib.sha256(text.encode()).hexdigest(): text
                for group in notices.values() for _, text in group}
    for package in packages:
        key = f"{package['name']} {package['version']}"
        category = "direct" if package["id"] in direct else "transitive"
        expression = package["license"] or "See package license"
        index.append(f"{key}  |  {category}  |  {expression}")
        index.append(package_url(package))
        index.extend(credits(package))
        references = []
        entries = notices[package["id"]]
        if not entries:
            url, digest = ROOT_LICENSES[package["name"], package["version"]]
            if digest not in verified:
                raise ValueError(f"Missing verified upstream licence for {key}")
            entries.append((url, verified[digest]))
        for filename, content in entries:
            number = texts.setdefault(content, len(texts) + 1)
            references.append(f"{filename} [{number:03d}]")
        index.append("    " + ", ".join(references) + "\n")

    lines = [
        "Rusty PDF Converter | Third-party notices",
        "====================================",
        "",
        f"Windows x64 | {len(packages)} Cargo runtime packages",
        "",
        "The index pairs each package's declared license expression with its",
        "source notice files. Bracketed numbers refer to the texts below.",
        "Identical texts appear once. The compiler's standard library notice",
        "appears separately at the end.",
        "",
        "When bundled, the optional camera RAW library and Windows runtime files",
        "have separate notices and license files alongside raw_r.dll.",
        "",
        "Runtime package index",
        "---------------------",
        "",
        *index,
        "License and attribution texts",
        "-----------------------------",
    ]
    for content, number in texts.items():
        lines.extend(["", f"[{number:03d}]", content])
    lines.extend(["", "Rust standard library", "---------------------", "", rust_library(), ""])
    output = "\n".join(lines)
    if re.search(r"(?i)(?<!\w)[A-Z]:[\\/]|file:///|[\\/]Users[\\/]|/home/", output):
        raise ValueError("The generated text contains a local path. Review the upstream notice.")
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, nargs="?", default=PROJECT / "resources")
    args = parser.parse_args()
    packages, direct = runtime_packages()
    content = make_notices(packages, direct)
    args.directory.mkdir(parents=True, exist_ok=True)
    output = args.directory / NOTICE
    output.write_text(content, encoding="utf-8", newline="\n")
    count = sum(p["id"] in direct for p in packages)
    print(f"{NOTICE} written for {count} direct and {len(packages)-count} transitive packages.")


if __name__ == "__main__":
    main()
