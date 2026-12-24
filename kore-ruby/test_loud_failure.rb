# frozen_string_literal: true

# Exit tests R1-R5 (docs/reviews/PR_SDK_LOUD_FAILURE.md).
# Needs the native library: set KORE_FFI_PATH or build kore-ffi into ../target/release.
require 'minitest/autorun'
require 'tmpdir'
require_relative 'kore_fileformat'

class TestLoudFailure < Minitest::Test
  FF = Kore::FileFormat
  DT = FF::DataType

  def with_path
    Dir.mktmpdir('kore_ruby') { |d| yield File.join(d, 'x.kore') }
  end

  def block_of(*cols)
    b = FF::DataBlock.new
    cols.each { |n, t, d| b.add_column(n, t, d) }
    b
  end

  # R1
  def test_roundtrip_all_supported_types_with_nulls
    with_path do |p|
      b = block_of(
        ['i', DT::I64, [1, nil, 3]],
        ['f', DT::F64, [1.5, 2.5, nil]],
        ['b', DT::BOOL, [true, false, nil]],
        ['s', DT::STR, ['a', nil, "h\u00e9llo"]]
      )
      Kore.write_file(p, b)
      r = Kore.read_file(p)
      assert_equal %w[i f b s], r.columns.map(&:name)
      assert_equal [DT::I64, DT::F64, DT::BOOL, DT::STR], r.columns.map(&:dtype)
      assert_equal [1, nil, 3], r.get_column('i').data
      assert_equal [1.5, 2.5, nil], r.get_column('f').data
      assert_equal [true, false, nil], r.get_column('b').data
      assert_equal ['a', nil, "h\u00e9llo"], r.get_column('s').data
    end
  end

  # R2
  def test_int64_beyond_2_pow_53_is_exact
    vals = [2**53 + 1, 2**63 - 1, -(2**63), 0]
    with_path do |p|
      Kore.write_file(p, block_of(['big', DT::I64, vals]))
      assert_equal vals, Kore.read_file(p).get_column('big').data
    end
  end

  # R3
  def test_unsupported_types_raise_naming_column_and_type_and_write_nothing
    { DT::ARRAY => 'ARRAY', DT::STRUCT => 'STRUCT', DT::STR_DICT => 'STR_DICT' }.each do |t, tn|
      with_path do |p|
        b = block_of(['good', DT::I64, [1, 2]], ['weird_col', t, [1, 2]])
        e = assert_raises(FF::UnsupportedColumnError) { Kore.write_file(p, b) }
        assert_includes e.message, 'weird_col'
        assert_includes e.message, tn
        refute File.exist?(p), 'no file may be created'
      end
    end
  end

  # R4
  def test_unknown_dtype_and_mismatched_data_raise
    with_path do |p|
      e = assert_raises(FF::UnsupportedColumnError) { Kore.write_file(p, block_of(['c1', 99, [1]])) }
      assert_includes e.message, 'c1'
      e = assert_raises(FF::UnsupportedColumnError) { Kore.write_file(p, block_of(['c2', DT::I64, ['x']])) }
      assert_includes e.message, 'c2'
      e = assert_raises(FF::UnsupportedColumnError) { Kore.write_file(p, block_of(['c3', DT::I64, [2**64]])) }
      assert_includes e.message, 'c3'
      refute File.exist?(p)
    end
  end

  # R5
  def test_phase3_methods_say_not_supported
    calls = [
      -> { Kore.encrypt_aes256('pw', 'd') },
      -> { Kore.decrypt_aes256('pw', 'd') },
      -> { FF.read_at_version('d', 1) },
      -> { FF.get_column_stats('d', 'c') },
      -> { FF.get_bloom_filter('d', 'c') },
    ]
    calls.each do |c|
      e = assert_raises(NotImplementedError) { c.call }
      assert_includes e.message, 'not supported'
      refute_includes e.message.downcase, 'pending'
    end
  end
end
