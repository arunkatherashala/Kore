"""Self-test for check_versions.py: the check passes on an unmutated copy and fails for each single drift.

Run: python -I -m pytest scripts/test_check_versions.py   (or python -I scripts/test_check_versions.py)
"""
import contextlib
import importlib.util
import io
import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('check_versions', HERE / 'check_versions.py')
cv = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cv)
REAL = cv.REPO
# the current version, so the test keeps working after a release bump
V = re.search(r'(?m)^version\s*=\s*"([^"]+)"', (REAL / 'pyproject.toml').read_text(encoding='utf-8')).group(1)
BUMP = V.rsplit('.', 1)[0] + '.' + str(int(V.rsplit('.', 1)[1]) + 1)

# (file, old text, new text): each mutation drifts exactly one place
MUTATIONS = [
    ('pyproject.toml', f'version = "{V}"', f'version = "{BUMP}"'),
    ('kore-python/pyproject.toml', f'version = "{V}"', f'version = "{BUMP}"'),
    ('setup.py', 'import', 'version = "1.0.0"\nimport'),
    ('kore-store/Cargo.toml', 'version = "1.6.0"', 'version = "1.6.1"'),
    ('kore-ffi/Cargo.toml', 'version = "1.6.7"', 'version = "1.6.8"'),
    ('kore-py/Cargo.toml', 'version = "2.0.0"', 'version = "2.0.1"'),
    ('kore-python/Cargo.toml', 'version = "0.1.0"', 'version = "0.1.1"'),
    ('kore-standalone/Cargo.toml', f'version     = "{V}"', f'version     = "{BUMP}"'),
    ('kore-node/package.json', f'"version": "{V}"', f'"version": "{BUMP}"'),
    ('kore-php/composer.json', f'"version": "{V}"', f'"version": "{BUMP}"'),
    ('csharp/Kore.FileFormat/Kore.FileFormat.csproj', f'<Version>{V}</Version>', f'<Version>{BUMP}</Version>'),
    ('csharp/Kore.FileFormat/Kore.FileFormat.csproj', f'<AssemblyVersion>{V}.0', f'<AssemblyVersion>{BUMP}.0'),
    ('csharp/Kore.FileFormat/KoreFileFormat.cs', 'Version = "2.0.0"', 'Version = "2.0.1"'),
    ('kore-ruby/kore_fileformat.gemspec', f'"{V}"', f'"{BUMP}"'),
    ('kore-ruby/kore_fileformat.rb', "VERSION = '2.0.0'", "VERSION = '2.0.1'"),
    ('kore-go/kore_fileformat.go', 'const Version = "2.0.0"', 'const Version = "2.0.1"'),
    ('kore-go/go.mod', f'bindings v{V}', f'bindings v{BUMP}'),
    ('kore-node/kore_fileformat.ts', "version = '2.0.0'", "version = '2.0.1'"),
    ('kore-php/KoreFileFormat.php', "VERSION = '2.0.0'", "VERSION = '2.0.1'"),
    ('maven/pom.xml', f'<version>{V}</version>', f'<version>{BUMP}</version>'),
    ('VERSION', V, BUMP),
    ('README.md', f'kore-fileformat:{V}', f'kore-fileformat:{BUMP}'),
    ('kore-python/README.md', f'kore-fileformat=={V}', f'kore-fileformat=={BUMP}'),
    ('kore-ffi/README.md', f'**Version {V}', f'**Version {BUMP}'),
    ('docs/USER_GUIDE.md', f'User Guide v{V}', f'User Guide v{BUMP}'),
    ('kore-python/kore_fileformat.py', f'__version__ = "{V}"', f'__version__ = "{BUMP}"'),
    ('kore-python/kore_fileformat.py', f'KORE FileFormat v{V}', f'KORE FileFormat v{BUMP}'),
    ('CHANGELOG.md', '## [Unreleased]', '## [9.9.9] - 2099-01-01\n\n## [Unreleased]'),
]


def _run(root):
    cv.REPO = root
    out = io.StringIO()
    try:
        with contextlib.redirect_stdout(out):
            rc = cv.main([])
    finally:
        cv.REPO = REAL
    return rc, out.getvalue()


def _copy(tmp):
    for rel in cv.all_files():
        dst = tmp / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(REAL / rel, dst)
    return tmp


def test_unmutated_copy_passes(tmp_path):
    rc, out = _run(_copy(tmp_path))
    assert rc == 0, out


def test_every_mutation_fails(tmp_path):
    root = _copy(tmp_path)
    for rel, old, new in MUTATIONS:
        path = root / rel
        original = path.read_bytes()
        text = original.decode('utf-8')
        assert old in text, f'mutation target missing: {rel}: {old!r}'
        path.write_bytes(text.replace(old, new, 1).encode('utf-8'))
        rc, out = _run(root)
        path.write_bytes(original)
        assert rc == 1, f'drift not detected: {rel}: {old!r} -> {new!r}\n{out}'
    rc, out = _run(root)
    assert rc == 0, out


if __name__ == '__main__':
    import tempfile
    for fn in (test_unmutated_copy_passes, test_every_mutation_fails):
        with tempfile.TemporaryDirectory() as d:
            fn(Path(d))
        print('pass', fn.__name__)
