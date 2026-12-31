"""Refresh Rust declarations and Lean theorem links in the offline reference."""

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PAGE = ROOT / "docs/state-model.html"
VISIBILITY = r"(?:pub(?:\(\w+\))? )?"


def declaration(path, name):
    source = (ROOT / path).read_text()
    # These declarations are top-level rustfmt blocks or single-line newtypes.
    match = re.search(
        rf"^{VISIBILITY}((?:enum|struct) {name}\b(?:\([^\n]*\);|[^\n]*\{{\n.*?^\}}))",
        source, re.M | re.S,
    )
    if not match:
        raise ValueError(f"Missing declaration for {name} in {path}")
    code = re.sub(r"^ +#\[.*?\]\n", "", match[1], flags=re.M)
    code = re.sub(r"^( +)pub(?:\(\w+\))? ", r"\1", code, flags=re.M)
    lines = code.splitlines()
    for i, line in enumerate(lines[1:], 1):
        if line.strip().startswith(("///", "}")):
            continue
        if not lines[i - 1].strip().startswith("///"):
            raise ValueError(f"Missing field comment in {name} for {line.strip()}")
    return [path, source.count("\n", 0, match.start()) + 1, code]


def proof_links(page):
    evidence = json.loads(page.split("const evidence = ", 1)[1].split(";\n", 1)[0])
    names = {rule for rule, _, _ in evidence.values()}
    proofs = ROOT / "scheduler/proofs"
    links = {}
    for path in [proofs / "Safety.lean", *sorted((proofs / "Proofs").glob("*.lean"))]:
        for line, text in enumerate(path.read_text().splitlines(), 1):
            match = re.match(r"theorem (\w+)\b", text)
            if match and match[1] in names:
                if match[1] in links:
                    raise ValueError(f"Ambiguous theorem: {match[1]}")
                links[match[1]] = f"{path.relative_to(proofs).as_posix()}#L{line}"
    if names != links.keys():
        raise ValueError(f"Missing theorems: {names - links.keys()}")
    before, rest = page.split("const proofSources = ", 1)
    return before + "const proofSources = " + json.dumps(links, indent=2) + ";\n" + rest.split(";\n", 1)[1]


def main():
    page = proof_links(PAGE.read_text())
    before, data = page.split("const types = ", 1)
    data, after = data.split(";\n", 1)
    entries = []
    for name, (path, _, _) in json.loads(data).items():
        row = json.dumps(declaration(path, name)).replace("</", r"<\/")
        entries.append(f"  {json.dumps(name)}: {row}")
    PAGE.write_text(before + "const types = {\n" + ",\n".join(entries) + "\n};\n" + after)


if __name__ == "__main__":
    main()
