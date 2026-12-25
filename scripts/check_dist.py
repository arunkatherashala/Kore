"""Verify the files about to be uploaded to PyPI and report which platforms they cover.

Usage: python -I scripts/check_dist.py <dist dir> [--version X.Y.Z]   (default: the version in pyproject.toml)

Required: one Linux x86_64 (manylinux) wheel, one Windows x64 wheel, one py3-none-any fallback wheel and
one sdist. Optional: one macOS arm64 and one macOS x86_64 wheel. A platform wheel must contain the kore-ffi
library of its platform and the fallback wheel must not contain any. Anything else in the directory is an error.
Exit status 0 when all of this holds, 1 otherwise. Stdlib only.
"""
import argparse
import os
import re
import sys
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# platform -> (regex for the whole platform tag, library name, first bytes of the library, required)
PLATFORMS = {
    'linux-x86_64': (r'(manylinux\w*_x86_64)(\.manylinux\w*_x86_64)*', 'libkore_ffi.so', b'\x7fELF', True),
    'windows-x64': (r'win_amd64', 'kore_ffi.dll', b'MZ', True),
    'macos-arm64': (r'macosx_\d+_\d+_arm64', 'libkore_ffi.dylib', b'\xcf\xfa\xed\xfe', False),
    'macos-x64': (r'macosx_\d+_\d+_x86_64', 'libkore_ffi.dylib', b'\xcf\xfa\xed\xfe', False),
}


def check(dist, version):
    """Return (found: name -> file name, problems: list of str)."""
    found, problems = {}, []

    def add(name, path):
        if name in found:
            problems.append(f'{path.name}: second file for {name} (already have {found[name]})')
        else:
            found[name] = path.name

    for path in sorted(dist.iterdir()):
        if path.name == f'kore_fileformat-{version}.tar.gz':
            add('sdist', path)
            continue
        m = re.fullmatch(r'kore_fileformat-([^-]+)-py3-none-(.+)\.whl', path.name)
        if not m or m.group(1) != version:
            problems.append(f'{path.name}: unexpected file (expected kore_fileformat {version}, py3-none wheel or sdist)')
            continue
        tag = m.group(2)
        try:
            with zipfile.ZipFile(path) as z:
                libs = {n: z.read(n)[:4] for n in z.namelist() if 'kore_ffi' in n.rsplit('/', 1)[-1]}
        except zipfile.BadZipFile:
            problems.append(f'{path.name}: not a zip file')
            continue
        if tag == 'any':
            if libs:
                problems.append(f'{path.name}: fallback wheel contains a native library: {sorted(libs)}')
            add('fallback', path)
            continue
        for name, (rx, lib, magic, _) in PLATFORMS.items():
            if re.fullmatch(rx, tag):
                if list(libs) != [f'_kore_native/{lib}']:
                    problems.append(f'{path.name}: expected exactly _kore_native/{lib}, found {sorted(libs)}')
                elif not libs[f'_kore_native/{lib}'].startswith(magic):
                    problems.append(f'{path.name}: {lib} is not a library for {name}')
                add(name, path)
                break
        else:
            problems.append(f'{path.name}: platform tag {tag!r} is not one we publish')
    for name in [n for n, p in PLATFORMS.items() if p[3]] + ['fallback', 'sdist']:
        if name not in found:
            problems.append(f'missing: {name}')
    return found, problems


def report(found):
    lines = [f'{"yes" if n in found else "NO "}  {n:13} {found.get(n, "")}'.rstrip() for n in [*PLATFORMS, 'fallback', 'sdist']]
    if not any(n.startswith('macos') for n in found):
        lines.append('No macOS wheel: macOS users get the pure-Python fallback wheel.')
    return lines


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('dist', type=Path)
    ap.add_argument('--version')
    a = ap.parse_args(argv)
    version = a.version or re.search(r'(?m)^version\s*=\s*"([^"]+)"', (REPO / 'pyproject.toml').read_text(encoding='utf-8')).group(1)
    found, problems = check(a.dist, version)
    lines = [f'kore-fileformat {version}: files for PyPI', *report(found)]
    print('\n'.join(lines))
    summary = os.environ.get('GITHUB_STEP_SUMMARY')
    if summary:
        with open(summary, 'a', encoding='utf-8') as f:
            f.write('### ' + lines[0] + '\n```\n' + '\n'.join(lines[1:]) + '\n```\n')
    for p in problems:
        print(f'::error::{p}')
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
