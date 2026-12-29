"""THIRD-PARTY-LICENSES.txt for the release archive (scripts/release/package.sh).

usage: licenses.py OUT JSON...

Each JSON is cargo-about's `--format json` for one program the archive
holds. Each license text is written once, with every crate under it
from any of them.

A crate published without its license file gets the license's template from
cargo-about, "Copyright (c) <year> <copyright holders>" and all. The MIT
license asks for the real notice, so it comes from the crate's own license
file when there is one, else from NOTICES. A crate in neither fails.
"""

import json
import pathlib
import sys

# The copyright lines in each project's repository, for the crates that
# leave the file out.
NOTICES = {
    "cookie-factory": "Copyright (c) 2017-2023 Geoffroy Couprie",
    "rquickjs-core": "Copyright (c) 2020 Mees Delzenne\nCopyright (c) 2025 Rquickjs Contributors",
    "swayipc-types": "Copyright (c) 2025 Jayce Fayne",
    "taffy": "Copyright (c) 2018 Visly Inc.\nCopyright (c) 2026 Taffy Authors",
}
TEMPLATE = "Copyright (c) <year> <copyright holders>"


def notice(text, crate):
    """TEXT as CRATE's authors give it, None when nobody has said."""
    if "<copyright holders>" not in text:
        return text
    beside = pathlib.Path(crate.get("manifest_path") or "/nonexistent/Cargo.toml").parent
    for f in sorted(beside.glob("LICENSE*")):
        own = f.read_text(encoding="utf-8").strip()
        if "copyright" in own.lower() and "<copyright holders>" not in own:
            return own
    if TEMPLATE in text and crate["name"] in NOTICES:
        return text.replace(TEMPLATE, NOTICES[crate["name"]])
    return None


def main(out, paths):
    texts = {}
    unknown = set()
    for path in paths:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
        for lic in data["licenses"]:
            for used in lic["used_by"]:
                c = used["crate"]
                text = notice(lic["text"].strip(), c)
                if text is None:
                    unknown.add(f"{c['name']} {c['version']} ({c.get('repository') or 'no repository'})")
                    continue
                entry = texts.setdefault((lic["id"], text), {"name": lic["name"], "crates": set()})
                entry["crates"].add((c["name"], c["version"], c.get("repository") or ""))
    if unknown:
        sys.exit(
            "licenses.py: no copyright notice for these crates; add the one in "
            "their repository to NOTICES:\n  " + "\n  ".join(sorted(unknown))
        )
    lines = [
        "Third-party licenses",
        "",
        "Strand's programs (strand, strand-auth, strand-dev, strand-eval) are",
        "built with the crates below, under these licenses. Strand itself is",
        "under MIT or Apache-2.0, at your option (LICENSE-MIT, LICENSE-APACHE).",
        "",
    ]
    for (lid, text), entry in sorted(texts.items(), key=lambda kv: (kv[0][0], sorted(kv[1]["crates"]))):
        lines.append("=" * 78)
        lines.append(f"{entry['name']} ({lid})")
        lines.append("")
        lines.append("Used by:")
        for name, version, repo in sorted(entry["crates"]):
            lines.append(f"  {name} {version}" + (f" ({repo})" if repo else ""))
        lines.append("")
        lines.append(text)
        lines.append("")
    with open(out, "w", encoding="utf-8") as f:
        f.write("\n".join(lines))


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2:])
