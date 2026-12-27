"""Reject personal home paths, email addresses, and internal project names in product source."""
from pathlib import Path
import re
import sys

root = Path(__file__).resolve().parents[1]
skip_dirs = {".git", "target", "node_modules", "native-bin", ".venv", "__pycache__", "dist"}
skip_names = {"LICENSE", "NOTICE", "package-lock.json", "Cargo.lock"}
scan_exts = {
    ".rs", ".swift", ".js", ".mjs", ".ts", ".tsx", ".html", ".css",
    ".json", ".md", ".yml", ".yaml", ".toml", ".py", ".sh",
}

patterns = (
    re.compile(r"/(?:Users|home)/[A-Za-z0-9_.-]+/"),
    re.compile(r"[A-Za-z0-9_.+%-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
    re.compile(r"\bnotabo\b", re.IGNORECASE),
)

failed = []
for path in sorted(root.rglob("*")):
    if not path.is_file():
        continue
    rel = path.relative_to(root)
    if any(part in skip_dirs for part in rel.parts):
        continue
    if path.name in skip_names or path.name.startswith("OFL-"):
        continue
    if path.suffix not in scan_exts:
        continue
    text = path.read_text(encoding="utf-8", errors="ignore")
    if any(pattern.search(text) for pattern in patterns):
        failed.append(str(rel))

if failed:
    print("Private identifier pattern in: " + ", ".join(failed), file=sys.stderr)
    sys.exit(1)
print("Product source privacy patterns passed; third-party licence notices excluded")
