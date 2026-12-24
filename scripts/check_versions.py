"""Check that every package file carries the same version as pyproject.toml.

The weekly release bumps the version in all language files; a file whose version had drifted
was never updated by a plain search-and-replace of the old number (for example
kore_fileformat.__version__ stayed at 1.7.30 while PyPI shipped 1.8.21). This check fails CI
when any file disagrees, so a drift is caught before a release.

Also checks the VERSION file and the version pins in READMEs and guides.

Usage (from the repo root): python -I scripts/check_versions.py [--expect X.Y.Z]
Exit status 0 when all agree, 1 otherwise. Stdlib only.
"""
import argparse
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# file -> list of (description, regex with one group = the version, expected suffix)
CHECKS = {
    'pyproject.toml': [('version', r'(?m)^version\s*=\s*"([^"]+)"', '')],
    'kore-python/kore_fileformat.py': [('__version__', r'(?m)^__version__\s*=\s*"([^"]+)"', '')],
    'kore-node/package.json': [('"version"', r'"version"\s*:\s*"([^"]+)"', '')],
    'kore-php/composer.json': [('"version"', r'"version"\s*:\s*"([^"]+)"', '')],
    'kore-ruby/kore_fileformat.gemspec': [('spec.version', r'spec\.version\s*=\s*"([^"]+)"', '')],
    'kore-go/go.mod': [('bindings comment', r'Go bindings v([0-9][^\s]*)', '')],
    'maven/pom.xml': [('project <version>', r'<version>([^<]+)</version>', '')],
    'csharp/Kore.FileFormat/Kore.FileFormat.csproj': [
        ('<Version>', r'<Version>([^<]+)</Version>', ''),
        ('<PackageVersion>', r'<PackageVersion>([^<]+)</PackageVersion>', ''),
        ('<AssemblyVersion>', r'<AssemblyVersion>([^<]+)</AssemblyVersion>', '.0'),
        ('<FileVersion>', r'<FileVersion>([^<]+)</FileVersion>', '.0'),
    ],
    'kore-standalone/Cargo.toml': [('version', r'(?m)^version\s*=\s*"([^"]+)"', '')],
}


# Docs: every version pin in these files must equal the package version (all matches are checked).
VERSION_FILE = 'VERSION'
DOC_PATTERNS = [
    r'\*\*Version (\d+\.\d+\.\d+)',
    r'User Guide v(\d+\.\d+\.\d+)',
    r'--version (\d+\.\d+\.\d+)',
    r'kore-fileformat@(\d+\.\d+\.\d+)',
    r'kore-fileformat==(\d+\.\d+\.\d+)',
    r'kore-fileformat -v (\d+\.\d+\.\d+)',
    r'kore-fileformat-(\d+\.\d+\.\d+)\.gem',
    r'kore-fileformat:(\d+\.\d+\.\d+)',
    r'kore-go@v(\d+\.\d+\.\d+)',
    r'kore_fileformat = "(\d+\.\d+\.\d+)"',
    r'<version>(\d+\.\d+\.\d+)</version>',
]
DOC_FILES = [
    'README.md',
    'docs/USER_GUIDE.md',
    'csharp/Kore.FileFormat/README.md',
    'kore-node/README.md',
    'kore-php/README.md',
    'kore-go/README.md',
    'kore-python/README.md',
    'kore-ruby/README.md',
    'kore-standalone/README.md',
    'maven/README.md',
]


def check_docs(want, problems):
    vp = REPO / VERSION_FILE
    got = vp.read_text(encoding='utf-8').strip() if vp.exists() else None
    if got != want:
        problems.append(f'{VERSION_FILE}: {got!r}, expected {want!r}')
    else:
        print(f'ok   {VERSION_FILE} = {got}')
    for rel in DOC_FILES:
        path = REPO / rel
        if not path.exists():
            problems.append(f'{rel}: missing')
            continue
        body = path.read_text(encoding='utf-8', errors='replace')
        bad = [(rx, v) for rx in DOC_PATTERNS for v in re.findall(rx, body) if v != want]
        for rx, v in bad:
            problems.append(f'{rel}: pins {v!r}, expected {want!r} (pattern {rx})')
        if not bad:
            print(f'ok   {rel} (no stale pins)')


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('--expect', help='required version (default: the one in pyproject.toml)')
    a = ap.parse_args(argv)
    text = (REPO / 'pyproject.toml').read_text(encoding='utf-8')
    want = a.expect or re.search(CHECKS['pyproject.toml'][0][1], text).group(1)
    problems = []
    for rel, checks in CHECKS.items():
        path = REPO / rel
        if not path.exists():
            problems.append(f'{rel}: missing')
            continue
        body = path.read_text(encoding='utf-8', errors='replace')
        for what, rx, suffix in checks:
            m = re.search(rx, body)  # first match: the package's own version
            got = m.group(1) if m else None
            if got != want + suffix:
                problems.append(f'{rel} {what}: {got!r}, expected {want + suffix!r}')
            else:
                print(f'ok   {rel} {what} = {got}')
    check_docs(want, problems)
    for p in problems:
        print(f'FAIL {p}')
    print(f'version {want}: ' + ('all files agree' if not problems else f'{len(problems)} mismatch(es)'))
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
