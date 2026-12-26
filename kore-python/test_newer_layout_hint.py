"""Files written by KORE >= 1.9.0 (layout kore-3) must be refused with an upgrade hint, never misparsed."""
import os
import struct
import sys

import pytest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kore_fileformat as k  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
HINT = "This file was written by KORE >= 1.9.0 (layout kore-3). Upgrade: pip install -U kore-fileformat"
ENVELOPED = ["table_auto.kore", "empty.kore", "preview_escape.kore"]


def _fx(name):
    return os.path.join(HERE, "fixtures", "kore3", name)


def _envelope(header_lines: str, payload: bytes) -> bytes:
    body = header_lines.encode()
    total = 24 + len(body)
    first = ("KORE2 offset=%010d\n" % total).encode()
    assert len(first) == 24
    return first + body + payload


@pytest.mark.parametrize("name", ENVELOPED)
@pytest.mark.parametrize("entry", ["read_file", "read_kore", "read_hybrid"])
def test_kore3_enveloped_fixture_is_refused_with_hint(name, entry):
    with pytest.raises(ValueError) as e:
        getattr(k, entry)(_fx(name))
    assert str(e.value) == HINT


def test_read_file_with_columns_is_refused_with_hint():
    with pytest.raises(ValueError) as e:
        k.read_file(_fx("table_auto.kore"), columns=["i"])
    assert str(e.value) == HINT


@pytest.mark.parametrize("magic", [b"K2RZ", b"K2RN"])
def test_payload_magic_alone_is_enough(magic, tmp_path):
    p = tmp_path / "x.kore"
    p.write_bytes(_envelope("# KORE v3\n", magic + b"\x00" * 32))
    for entry in ("read_file", "read_kore", "read_hybrid"):
        with pytest.raises(ValueError) as e:
            getattr(k, entry)(p)
        assert str(e.value) == HINT


def test_older_layouts_are_not_refused(tmp_path):
    k._refuse_newer_layout(os.path.join(HERE, "fixtures", "legacy_v3.kore"))
    p = tmp_path / "native.kore"
    p.write_bytes(_envelope("# KORE v3\n# Layout: native-1\n", b"KORE" + b"\x00" * 32))
    k._refuse_newer_layout(p)
    q = tmp_path / "k2rw.hkore"
    q.write_bytes(_envelope("# KORE v3\n", struct.pack("<4sIH", b"K2RW", 0, 0)))
    k._refuse_newer_layout(q)


def test_raw_and_missing_inputs_are_left_to_the_old_paths(tmp_path):
    k._refuse_newer_layout(_fx("raw_kore3.kore"))  # raw payload shares the legacy 'KORE' magic: not detectable
    short = tmp_path / "s.kore"
    short.write_bytes(b"KORE")
    k._refuse_newer_layout(short)
