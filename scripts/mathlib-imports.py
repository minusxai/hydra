#!/usr/bin/env python3
"""List direct Mathlib imports for the selective Lean cache download."""
import re
from pathlib import Path

IMP_RE = re.compile(
    r"^\s*(?:public\s+|meta\s+|private\s+)*import\s+(?:all\s+)?([A-Za-z0-9_.]+)",
    re.M,
)


def collect_mathlib_roots(proofs_dir: Path) -> list[str]:
    roots: set[str] = set()
    scan_dir = proofs_dir / ".lake" / "packages" / "aeneas" / "backends" / "lean" / "Aeneas"
    if scan_dir.exists():
        for f in scan_dir.rglob("*.lean"):
            for m in IMP_RE.findall(f.read_text(errors="ignore")):
                if m.startswith("Mathlib."):
                    roots.add(m)
    return sorted(roots)


if __name__ == "__main__":
    imports = collect_mathlib_roots(Path.cwd())
    if not imports:
        raise SystemExit("No Mathlib imports found in Aeneas")
    print(" ".join(imports))
