# frozen_string_literal: true

# Exit tests S1-S5 (docs/reviews/PR_SDK_CANONICAL.md): canonical kore-3 read and write.
# Needs the native library: set KORE_FFI_PATH or build kore-ffi into ../target/release.
require 'minitest/autorun'
require 'tmpdir'
require 'fileutils'
require_relative 'kore_fileformat'

class TestCanonical < Minitest::Test
  FF = Kore::FileFormat
  DT = FF::DataType
  ROOT = File.expand_path('..', __dir__)
  CANON = File.join(ROOT, 'tests', 'fixtures', 'canonical')
  CONF2 = File.join(ROOT, 'tests', 'conformance-v2')
  MASK = 0xFFFF_FFFF_FFFF_FFFF

  def fnv(h, bytes)
    bytes.each_byte { |b| h = ((h ^ b) * 0x100000001b3) & MASK }
    h
  end

  # 'rows N;name type nulls hex;...' (FNV-1a 64 scheme of conformance/README.md)
  def digest(block)
    out = ["rows #{block.num_rows}"]
    block.columns.each do |c|
      h = 0xcbf29ce484222325
      nulls = 0
      c.data.each do |v|
        if v.nil?
          nulls += 1
          h = fnv(h, "\x00".b)
          next
        end
        h = fnv(h, "\x01".b)
        h = case c.dtype
            when DT::I64 then fnv(h, [v].pack('q<'))
            when DT::F64 then fnv(h, [v.nan? ? 0x7FF8_0000_0000_0001 : [v].pack('E').unpack1('Q<')].pack('Q<'))
            when DT::BOOL then fnv(h, [v ? 1 : 0].pack('C'))
            else u = v.b; fnv(h, [u.bytesize].pack('L<') + u)
            end
      end
      ty = { DT::I64 => 'i64', DT::F64 => 'f64', DT::BOOL => 'bool' }.fetch(c.dtype, 'str')
      out << "#{c.name} #{ty} #{nulls} #{format('%016x', h)}"
    end
    out.join(';')
  end

  def unescape(s)
    s.gsub(/\\(\\|x(\h{2})|u(\h{4})|U(\h{8}))/) do
      m = Regexp.last_match
      m[1] == '\\' ? '\\' : [(m[2] || m[3] || m[4]).hex].pack('U')
    end
  end

  # file name => digest text, from an expected.txt
  def expected(path)
    res = {}
    cur = nil
    File.read(path, encoding: 'UTF-8').each_line do |l|
      l = l.chomp
      next if l.empty? || l.start_with?('#')
      if l.start_with?('== ')
        cur = l.split[1]
        res[cur] = []
      elsif l.start_with?('rows ')
        res[cur] << l
      else
        name, ty, nulls, hex = l.rpartition(' ').then { |a, _, hx| a.rpartition(' ').then { |b, _, n| b.rpartition(' ').then { |c, _, t| [c, t, n, hx] } } }
        res[cur] << "#{unescape(name)} #{ty} #{nulls} #{hex}"
      end
    end
    res.transform_values { |v| v.join(';') }
  end

  def tsv(path)
    lines = File.read(path, encoding: 'UTF-8').gsub("\r\n", "\n").split("\n").reject(&:empty?)
    head = lines.first.split("\t", -1)
    lines.drop(1).map { |l| head.zip(l.split("\t", -1)).to_h }
  end

  def attempt(path)
    [:ok, digest(Kore.read_file(path))]
  rescue StandardError, NotImplementedError => e
    [:refuse, e.message]
  end

  # S1a / S4 (manifest rows)
  def test_manifest_rows
    digests = tsv(File.join(CONF2, 'digests.tsv')).to_h { |r| [r['id'], r['digest']] }
    checked = 0
    tsv(File.join(CONF2, 'manifest.tsv')).each do |row|
      ideal = row['sdk']
      next if ideal == 'na'
      path = File.join(CONF2, row['fixture'])
      kind, got = attempt(path)
      if row['known_fail'].split(',').include?('sdk')
        refute_equal ideal == 'refuse' ? :refuse : :never, kind, "#{row['fixture']}: known_fail sdk now passes (XPASS), remove the entry"
        next
      end
      case ideal
      when 'ok'
        assert_equal :ok, kind, "#{row['fixture']}: expected to decode, got: #{got}"
        assert_equal digests.fetch(row['digest']), got, row['fixture']
      when 'refuse'
        assert_equal :refuse, kind, "#{row['fixture']}: must refuse loudly"
      when 'either'
        assert_equal digests.fetch(row['digest']), got, row['fixture'] if kind == :ok
      else flunk "bad sdk expectation #{ideal}"
      end
      checked += 1
    end
    assert_operator checked, :>=, 28
  end

  # S1b
  def test_canonical_fixture_digests
    n = 0
    [File.join(CANON, 'expected.txt'), File.join(CANON, 'sdk', 'expected.txt')].each do |exp|
      expected(exp).each do |file, want|
        kind, got = attempt(File.join(File.dirname(exp), file))
        assert_equal :ok, kind, "#{file}: #{got}"
        assert_equal want, got, file
        n += 1
      end
    end
    assert_operator n, :>=, 11
  end

  # S4
  def test_refusal_fixtures_raise
    files = Dir[File.join(CANON, 'refusals', '*.kore')]
    assert_operator files.size, :>=, 6
    files.each do |f|
      kind, got = attempt(f)
      assert_equal :refuse, kind, "#{File.basename(f)} must refuse (decoded: #{got.to_s[0, 80]})"
    end
  end

  BIG = (2**53) + 1
  def std_block
    b = FF::DataBlock.new
    b.add_column('i', DT::I64, [0, 1, nil, -1, BIG, (2**63) - 1, -(2**63)])
    b.add_column('f', DT::F64, [1.5, nil, -0.0, 3.141592653589793, 1e300, -2.5e-300, nil])
    b.add_column('b', DT::BOOL, [true, false, nil, true, false, true, nil])
    b.add_column('s', DT::STR, ['', 'a', nil, "h\u00e9llo \u20ac", "\u65e5\u672c\u8a9e", "line\nbreak", 'x'])
    b
  end

  def assert_std(r)
    s = std_block
    assert_equal s.columns.map(&:name), r.columns.map(&:name)
    assert_equal s.columns.map(&:dtype), r.columns.map(&:dtype)
    assert_equal 7, r.num_rows
    s.columns.zip(r.columns).each do |a, b|
      assert_equal a.data.map { |v| v.is_a?(Float) ? [v].pack('E') : v }, b.data.map { |v| v.is_a?(Float) ? [v].pack('E') : v }, a.name
    end
  end

  # S2 + S3 (SDK writes)
  def test_write_is_canonical_and_round_trips
    Dir.mktmpdir('kore_ruby') do |d|
      p = File.join(d, 'x.kore')
      Kore.write_file(p, std_block)
      head = File.binread(p, 400)
      assert head.start_with?('KORE2 offset='), 'canonical envelope expected'
      assert_includes head, "# Layout: kore-3\n"
      assert_std Kore.read_file(p)
      out = ENV['KORE_SDK_OUT_DIR']
      FileUtils.cp(p, File.join(out, 'ruby_written.kore')) if out && !out.empty?
    end
  end

  # S3 (Python writes)
  def test_reads_file_written_by_python
    assert_std Kore.read_file(File.join(CANON, 'sdk', 'py_written.kore'))
  end

  # S4: a damaged copy of an SDK-written file is refused
  def test_damaged_sdk_file_refused
    Dir.mktmpdir('kore_ruby') do |d|
      p = File.join(d, 'x.kore')
      Kore.write_file(p, std_block)
      raw = File.binread(p)
      File.binwrite(p, raw.byteslice(0, raw.bytesize - 9))
      assert_raises(RuntimeError) { Kore.read_file(p) }
      bad = raw.dup
      bad.setbyte(bad.bytesize - 3, bad.getbyte(bad.bytesize - 3) ^ 0xFF)
      File.binwrite(p, bad)
      assert_raises(RuntimeError) { Kore.read_file(p) }
    end
  end

  # S5
  def test_unsupported_types_still_raise_and_create_no_file
    Dir.mktmpdir('kore_ruby') do |d|
      p = File.join(d, 'x.kore')
      b = FF::DataBlock.new
      b.add_column('weird_col', DT::ARRAY, [1, 2])
      e = assert_raises(FF::UnsupportedColumnError) { Kore.write_file(p, b) }
      assert_includes e.message, 'weird_col'
      refute File.exist?(p)
    end
  end
end
