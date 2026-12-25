"""Check that every package file carries the same version as pyproject.toml.

The weekly release bumps the version in all language files; a file whose version had drifted
was never updated by a plain search-and-replace of the old number (for example
kore_fileformat.__version__ stayed at 1.7.30 while PyPI shipped 1.8.21). This check fails CI
when any file disagrees, so a drift is caught before a release.

Also checks the VERSION file, the version pins in READMEs and guides, in-code version strings, the
CHANGELOG top entry, and pins the versions that are known to differ on purpose (see RUNTIME_CONSTANTS and
INDEPENDENT_CRATES: each is either asserted equal to the manifest or pinned to an explicit value with a reason,
so a change to one of them has to be made on purpose in this file too).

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
    'kore-python/pyproject.toml': [('version', r'(?m)^version\s*=\s*"([^"]+)"', '')],
    'kore-python/kore_fileformat.py': [
        ('__version__', r'(?m)^__version__\s*=\s*"([^"]+)"', ''),
        # written into every file made by write_with_metadata, so it must follow the release
        ('created_by string', r'KORE FileFormat v(\d+\.\d+\.\d+)', ''),
    ],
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


# Constants that are KNOWN to differ from the package version. Policy: each is pinned to its current value
# (so editing one without editing this table fails the check), and the reason is recorded here.
# file -> (regex with one group, pinned value, reason)
RUNTIME_CONSTANTS = {
    # The wrappers' runtime constant is the wrapper API level (2.0.0), not the release number: the
    # tests of each SDK assert it, and published releases 1.x already ship it. Changing it is an API decision.
    'csharp/Kore.FileFormat/KoreFileFormat.cs': (r'const string Version = "([^"]+)"', '2.0.0'),
    'csharp/Kore.FileFormat/KoreFileFormatTests.cs': (r'Assert\.Equal\("([^"]+)", KoreFileFormat\.Version\)', '2.0.0'),
    'kore-go/kore_fileformat.go': (r'(?m)^const Version = "([^"]+)"', '2.0.0'),
    'kore-go/kore_fileformat_test.go': (r'if Version != "([^"]+)"', '2.0.0'),
    'kore-node/kore_fileformat.ts': (r"export const version = '([^']+)'", '2.0.0'),
    'kore-php/KoreFileFormat.php': (r"(?m)^const VERSION = '([^']+)'", '2.0.0'),
    'kore-ruby/kore_fileformat.rb': (r"VERSION = '([^']+)'", '2.0.0'),
    'kore-ruby/test_kore_fileformat.rb': (r"assert_equal '([^']+)', Kore::FileFormat::VERSION", '2.0.0'),
}

# Crates that are versioned on their own (not released with the SDKs). Pinned for the same reason; kore-standalone
# is NOT here because it is released with the SDKs and is checked against the package version in CHECKS.
INDEPENDENT_CRATES = {
    'kore-store/Cargo.toml': '1.6.0',
    'kore-ffi/Cargo.toml': '1.6.7',
    'kore-py/Cargo.toml': '2.0.0',
    'kore-python/Cargo.toml': '0.1.0',
}
CARGO_VERSION_RX = r'(?m)^version\s*=\s*"([^"]+)"'

# Not checked on purpose: the OLD released version used by the compatibility job (.github/workflows/ci.yml
# OLD_VERSION and kore-python/compat_check.py) must stay at a PUBLISHED release and changes only when that
# job is retargeted; docs/*.md prose that names past releases is history, not a pin.
# Files that must hold no hard-coded version at all (the version comes from pyproject.toml).
NO_LITERAL_VERSION = {'setup.py': r'(?m)^\s*version\s*=\s*[\'"]\d'}
CHANGELOG = 'CHANGELOG.md'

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
]  # (kore-ffi README crate pins differ: those crates are versioned alone)
DOC_FILES = [
    'README.md',
    'docs/USER_GUIDE.md',
    'csharp/Kore.FileFormat/README.md',
    'kore-node/README.md',
    'kore-php/README.md',
    'kore-go/README.md',
    'kore-ffi/README.md',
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


def _semver(v):
    return tuple(int(x) for x in v.split('.'))


def check_extra(want, problems):
    """Runtime constants, independent crates, literal-free files and the CHANGELOG top entry."""
    for rel, (rx, pinned) in RUNTIME_CONSTANTS.items():
        path = REPO / rel
        m = re.search(rx, path.read_text(encoding='utf-8', errors='replace')) if path.exists() else None
        if not m or m.group(1) != pinned:
            problems.append(f'{rel}: runtime constant {m.group(1) if m else None!r}, allow-listed value is {pinned!r}')
        else:
            print(f'ok   {rel} runtime constant = {pinned} (allow-listed)')
    for rel, pinned in INDEPENDENT_CRATES.items():
        path = REPO / rel
        m = re.search(CARGO_VERSION_RX, path.read_text(encoding='utf-8')) if path.exists() else None
        if not m or m.group(1) != pinned:
            problems.append(f'{rel}: crate version {m.group(1) if m else None!r}, allow-listed value is {pinned!r}')
        else:
            print(f'ok   {rel} = {pinned} (independent crate, allow-listed)')
    for rel, rx in NO_LITERAL_VERSION.items():
        path = REPO / rel
        if not path.exists():
            problems.append(f'{rel}: missing')
        elif re.search(rx, path.read_text(encoding='utf-8', errors='replace')):
            problems.append(f'{rel}: hard-coded version literal (must not carry one)')
        else:
            print(f'ok   {rel} (no hard-coded version)')
    path = REPO / CHANGELOG
    if not path.exists():
        problems.append(f'{CHANGELOG}: missing')
        return
    body = path.read_text(encoding='utf-8', errors='replace')
    top = re.search(r'(?m)^## \[(\d+\.\d+\.\d+)\]', body)
    unreleased = re.search(r'(?m)^## \[Unreleased\]', body)
    if not top:
        problems.append(f'{CHANGELOG}: no versioned entry')
    elif _semver(top.group(1)) > _semver(want):
        problems.append(f'{CHANGELOG}: top entry {top.group(1)} is newer than the package version {want}')
    elif top.group(1) != want and not unreleased:
        problems.append(f'{CHANGELOG}: top entry {top.group(1)} is not {want} and there is no [Unreleased] section')
    else:
        print(f'ok   {CHANGELOG} top entry {top.group(1)} (package {want}; gaps are documented in the file)')


def all_files():
    """Every file this check reads (the self-test copies exactly these)."""
    out = set(CHECKS) | set(RUNTIME_CONSTANTS) | set(INDEPENDENT_CRATES) | set(NO_LITERAL_VERSION) | set(DOC_FILES)
    return sorted(out | {VERSION_FILE, CHANGELOG, 'pyproject.toml'})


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
    check_extra(want, problems)
    for p in problems:
        print(f'FAIL {p}')
    print(f'version {want}: ' + ('all files agree' if not problems else f'{len(problems)} mismatch(es)'))
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
