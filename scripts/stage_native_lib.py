"""Copy the built kore-ffi shared library into kore-python/_kore_native/ for wheel building.

Usage: python scripts/stage_native_lib.py [target_dir]   (default: <repo>/target, or CARGO_TARGET_DIR)
Exits non-zero if the library is not found. Build first: cargo build --release -p kore-ffi
"""
import os
import shutil
import sys
from pathlib import Path

NAMES = {"win32": "kore_ffi.dll", "darwin": "libkore_ffi.dylib"}


def main() -> int:
    repo = Path(__file__).resolve().parent.parent
    target = Path(sys.argv[1] if len(sys.argv) > 1 else os.environ.get("CARGO_TARGET_DIR", repo / "target"))
    name = NAMES.get(sys.platform, "libkore_ffi.so")
    src = target / "release" / name
    if not src.is_file():
        print(f"error: {src} not found; run 'cargo build --release -p kore-ffi' first", file=sys.stderr)
        return 1
    dest_dir = repo / "kore-python" / "_kore_native"
    dest_dir.mkdir(parents=True, exist_ok=True)
    for old in dest_dir.glob("*kore_ffi*"):
        old.unlink()
    shutil.copy2(src, dest_dir / name)
    print(f"staged {src} -> {dest_dir / name} ({(dest_dir / name).stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
