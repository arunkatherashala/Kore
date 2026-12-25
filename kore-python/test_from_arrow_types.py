"""from_arrow: every Arrow type is either stored exactly or refused loudly (never stringified)."""
import datetime as dt
import decimal
import os
import sys

import pytest

pa = pytest.importorskip('pyarrow')
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kore_fileformat as kf  # noqa: E402

D = dt.date(2024, 5, 1)
REFUSED = {
    'date32': pa.array([D, None], pa.date32()),
    'date64': pa.array([D, None], pa.date64()),
    'timestamp': pa.array([dt.datetime(2024, 5, 1, 1, 2, 3), None], pa.timestamp('us')),
    'timestamp_tz': pa.array([dt.datetime(2024, 5, 1, 1, 2, 3), None], pa.timestamp('ns', tz='UTC')),
    'time32': pa.array([dt.time(1, 2, 3), None], pa.time32('s')),
    'time64': pa.array([dt.time(1, 2, 3), None], pa.time64('us')),
    'duration': pa.array([dt.timedelta(seconds=5), None], pa.duration('us')),
    'decimal': pa.array([decimal.Decimal('1.25'), None], pa.decimal128(10, 2)),
    'binary': pa.array([b'ab', None], pa.binary()),
    'large_binary': pa.array([b'ab', None], pa.large_binary()),
    'fixed_binary': pa.array([b'ab', None], pa.binary(2)),
    'list': pa.array([[1, 2], None], pa.list_(pa.int64())),
    'struct': pa.array([{'a': 1}, None], pa.struct([('a', pa.int64())])),
    'null': pa.nulls(2),
    'dict_int': pa.array([1, 2], pa.int64()).dictionary_encode(),
}


@pytest.mark.parametrize('label', sorted(REFUSED))
def test_unsupported_type_raises_and_writes_nothing(tmp_path, label):
    arr = REFUSED[label]
    t = pa.table({'ok': pa.array([1, 2], pa.int64()), 'bad_col': arr})
    p = tmp_path / 'x.kore'
    with pytest.raises(TypeError) as e:
        kf.from_arrow(str(p), t)
    assert 'bad_col' in str(e.value) and str(arr.type) in str(e.value)
    assert not p.exists()


EXACT = {
    'int64': pa.array([1, None, -3], pa.int64()),
    'int32': pa.array([1, None, -3], pa.int32()),
    'uint32': pa.array([1, None, 4294967295], pa.uint32()),
    'uint64_ok': pa.array([1, None, 9223372036854775807], pa.uint64()),
    'float64': pa.array([1.5, None, -2.25], pa.float64()),
    'float32': pa.array([1.5, None, -2.25], pa.float32()),
    'bool': pa.array([True, None, False], pa.bool_()),
    'string': pa.array(['a', None, 'c'], pa.string()),
    'large_string': pa.array(['a', None, 'c'], pa.large_string()),
    'dict_string': pa.array(['a', None, 'a']).dictionary_encode(),
}


@pytest.mark.parametrize('label', sorted(EXACT))
def test_supported_type_round_trips_values_and_nulls(tmp_path, label):
    arr = EXACT[label]
    p = str(tmp_path / 'x.kore')
    kf.from_arrow(p, pa.table({'c': arr}))
    back = kf.to_arrow(p).column('c').to_pylist()
    assert back == arr.to_pylist()


def test_uint64_above_int64_max_raises(tmp_path):
    p = tmp_path / 'x.kore'
    with pytest.raises(TypeError) as e:
        kf.from_arrow(str(p), pa.table({'big': pa.array([2 ** 63], pa.uint64())}))
    assert 'big' in str(e.value) and 'uint64' in str(e.value)
    assert not p.exists()
