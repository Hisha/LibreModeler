#!/usr/bin/env python3
"""Check the original assignment pack layout without modifying files."""
from pathlib import Path
import hashlib
import json
import sys

root = Path(__file__).resolve().parent.parent
manifest = json.loads((root / "assignment-manifest.json").read_text(encoding="utf-8"))
errors = []
digest = hashlib.sha256((root / "DESIGN.md").read_bytes()).hexdigest()
if digest != manifest["design_sha256"]:
    errors.append("DESIGN.md differs from the recorded design baseline")
seen = set()
for item in manifest["assignments"]:
    name = item["id"]
    if name in seen:
        errors.append(f"Duplicate assignment: {name}")
    for dep in item["dependencies"]:
        if dep not in seen:
            errors.append(f"{name}: dependency {dep} is missing or out of order")
    folder = root / "assignments" / name
    for filename in ("assignment.md", "assignment-progress.md"):
        if not (folder / filename).is_file():
            errors.append(f"{name}: missing {filename}")
    if not (folder / "evidence").is_dir():
        errors.append(f"{name}: missing evidence directory")
    seen.add(name)
if errors:
    print("\n".join(errors), file=sys.stderr)
    sys.exit(1)
print(f"Pack valid: {len(seen)} assignments, ordered dependencies and design checksum")
