#!/usr/bin/env python3
"""Repo-checkout shim. Installed users just run: pip install kore-fileformat && kore-mcp
Canonical module: kore-python/kore_mcp_server.py (shipped in the wheel)."""
import importlib.util
import os
import sys

_spec = importlib.util.spec_from_file_location(
    "_kore_mcp_server_impl",
    os.path.join(os.path.dirname(os.path.abspath(__file__)),
                 "kore-python", "kore_mcp_server.py"))
_impl = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_impl)
globals().update({k: v for k, v in vars(_impl).items() if not k.startswith("__")})

if __name__ == "__main__":
    sys.exit(main())
