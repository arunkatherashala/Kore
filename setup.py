"""Platform-wheel support for the bundled kore-ffi shared library.

Metadata lives in pyproject.toml. This file only decides whether the build is a platform
wheel (a library is staged in kore-python/_kore_native/, see scripts/stage_native_lib.py)
or the pure-Python fallback (sdist, or a wheel built without the library).
Set KORE_REQUIRE_NATIVE=1 to make a build without the library fail instead of falling back.
"""
import os
from pathlib import Path

from setuptools import setup
from setuptools.dist import Distribution

NATIVE_DIR = Path(__file__).resolve().parent / "kore-python" / "_kore_native"
HAS_NATIVE = any(NATIVE_DIR.glob("*kore_ffi*"))

if os.environ.get("KORE_REQUIRE_NATIVE") == "1" and not HAS_NATIVE:
    raise SystemExit(
        f"KORE_REQUIRE_NATIVE=1 but no kore_ffi library is staged in {NATIVE_DIR}; "
        "run: cargo build --release -p kore-ffi && python scripts/stage_native_lib.py"
    )

cmdclass = {}
try:
    from wheel.bdist_wheel import bdist_wheel

    class PlatformWheel(bdist_wheel):
        """The library is loaded through ctypes, so the wheel is Python-version independent."""

        def finalize_options(self):
            super().finalize_options()
            if HAS_NATIVE:
                self.root_is_pure = False

        def get_tag(self):
            python, abi, plat = super().get_tag()
            if HAS_NATIVE:
                return "py3", "none", plat
            return python, abi, plat

    cmdclass["bdist_wheel"] = PlatformWheel
except ImportError:
    if HAS_NATIVE:
        raise SystemExit("the 'wheel' package is required to build a platform wheel")


class NativeDistribution(Distribution):
    def has_ext_modules(self):
        return HAS_NATIVE


setup(cmdclass=cmdclass, distclass=NativeDistribution)
