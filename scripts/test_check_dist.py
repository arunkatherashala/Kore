"""Tests for check_dist.py. Run: python -I -m pytest scripts/test_check_dist.py"""
import importlib.util
import zipfile
from pathlib import Path

import pytest

spec = importlib.util.spec_from_file_location('check_dist', Path(__file__).resolve().parent / 'check_dist.py')
cd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cd)

V = '9.8.7'
SO, DLL, DYLIB = ('libkore_ffi.so', b'\x7fELF'), ('kore_ffi.dll', b'MZ\x90\0'), ('libkore_ffi.dylib', b'\xcf\xfa\xed\xfe')
LINUX = 'manylinux_2_17_x86_64.manylinux2014_x86_64'


def wheel(d, tag, lib=None, version=V):
    with zipfile.ZipFile(d / f'kore_fileformat-{version}-py3-none-{tag}.whl', 'w') as z:
        z.writestr('kore_fileformat.py', '')
        z.writestr('_kore_native/__init__.py', '')
        if lib:
            z.writestr(f'_kore_native/{lib[0]}', lib[1] + b'rest')


@pytest.fixture
def dist(tmp_path):
    wheel(tmp_path, LINUX, SO)
    wheel(tmp_path, 'win_amd64', DLL)
    wheel(tmp_path, 'any')
    (tmp_path / f'kore_fileformat-{V}.tar.gz').write_bytes(b'x')
    return tmp_path


@pytest.mark.parametrize('mac', [[], ['macosx_11_0_arm64'], ['macosx_11_0_arm64', 'macosx_11_0_x86_64']])
def test_accepts(dist, mac, capsys):
    for tag in mac:
        wheel(dist, tag, DYLIB)
    assert cd.main([str(dist), '--version', V]) == 0
    assert ('No macOS wheel' in capsys.readouterr().out) == (not mac)


def _rm(pattern):
    return lambda d: [p.unlink() for p in d.glob(pattern)]


@pytest.mark.parametrize('change, message', [
    (lambda d: wheel(d, 'win_amd64'), 'expected exactly'),
    (lambda d: wheel(d, 'win_amd64', SO), 'expected exactly'),
    (lambda d: wheel(d, LINUX, (SO[0], b'MZ\0\0')), 'is not a library for'),
    (lambda d: wheel(d, 'macosx_11_0_arm64'), 'expected exactly'),
    (lambda d: wheel(d, 'any', SO), 'fallback wheel contains'),
    (_rm('*manylinux*'), 'missing: linux-x86_64'),
    (_rm('*win_amd64*'), 'missing: windows-x64'),
    (_rm('*none-any*'), 'missing: fallback'),
    (_rm('*.tar.gz'), 'missing: sdist'),
    (lambda d: wheel(d, 'manylinux_2_28_x86_64', SO), 'second file for'),
    (lambda d: wheel(d, 'win_arm64', DLL), 'is not one we publish'),
    (lambda d: wheel(d, 'linux_x86_64', SO), 'is not one we publish'),
    (lambda d: wheel(d, 'macosx_11_0_arm64', DYLIB, version='9.8.6'), 'unexpected file'),
    (lambda d: (d / 'notes.txt').write_text('x'), 'unexpected file'),
])
def test_refuses(dist, change, message, capsys):
    change(dist)
    assert cd.main([str(dist), '--version', V]) == 1
    assert message in capsys.readouterr().out
