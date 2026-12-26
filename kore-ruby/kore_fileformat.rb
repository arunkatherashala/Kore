# frozen_string_literal: true

require 'fiddle'
require 'fiddle/import'

module Kore
  # KORE columnar format bindings for Ruby via Fiddle.
  #
  # Features:
  #   - Read/write canonical kore-3 files (older native containers are read too)
  #   - Target set of 11 ACID features (not all implemented; see README)
  #   - Native Ruby types (Arrays, Hashes)
  #   - Idiomatic Ruby API
  #
  # Example:
  #   require 'kore'
  #
  #   # Create data block
  #   block = Kore::DataBlock.new
  #   block.add_column('numbers', Kore::DataType::I64, [1, 2, 3, 4, 5])
  #   block.add_column('names', Kore::DataType::STR, %w[a b c d e])
  #
  #   # Write file
  #   Kore.write_file('/tmp/data.kore', block)
  #
  #   # Read file
  #   restored = Kore.read_file('/tmp/data.kore')
  #   puts "Rows: #{restored.num_rows}, Cols: #{restored.num_columns}"
  class FileFormat
    # ─────────────────────────────────────────────────────────────────────────
    # DATA TYPES & ENUMS
    # ─────────────────────────────────────────────────────────────────────────

    # KORE column data types (must match Rust DType enum).
    module DataType
      I64      = 1  # 64-bit signed integer
      F64      = 2  # 64-bit floating point
      BOOL     = 3  # Boolean
      STR      = 4  # UTF-8 string
      STR_DICT = 5  # Dictionary-encoded string
      ARRAY    = 6  # Nested array
      STRUCT   = 7  # Nested struct
    end

    # KORE compression codecs (must match Rust Compression enum).
    module Compression
      RAW     = 0  # No compression
      RLE     = 1  # Run-length encoding
      DELTA   = 2  # Delta encoding
      DICT    = 3  # Dictionary encoding
      NAN_RAW = 4  # Special NaN handling
      DEFLATE = 5  # Deflate/LZ4
      ZSTD    = 6  # ZSTD compression
    end

    # ─────────────────────────────────────────────────────────────────────────
    # CORE CLASSES
    # ─────────────────────────────────────────────────────────────────────────

    # Column statistics for predicate pushdown.
    class ColumnStats
      attr_accessor :min_value, :max_value, :null_count, :cardinality, :crc32

      def initialize(min_value: nil, max_value: nil, null_count: 0, cardinality: 0, crc32: 0)
        @min_value = min_value
        @max_value = max_value
        @null_count = null_count
        @cardinality = cardinality
        @crc32 = crc32
      end

      def to_h
        {
          min_value: @min_value,
          max_value: @max_value,
          null_count: @null_count,
          cardinality: @cardinality,
          crc32: @crc32,
        }
      end
    end

    # Single column in a data block.
    class Column
      attr_accessor :name, :dtype, :data, :stats

      def initialize(name, dtype, data, stats = nil)
        @name = name
        @dtype = dtype
        @data = data
        @stats = stats
      end

      def to_h
        {
          name: @name,
          type: @dtype,
          data: @data,
          stats: @stats&.to_h,
        }
      end
    end

    # Raised when data cannot be stored faithfully. Never swallowed.
    class UnsupportedColumnError < StandardError; end

    # Multi-column data structure.
    class DataBlock
      attr_reader :columns, :num_rows

      def initialize
        @columns = []
        @num_rows = 0
      end

      # Add a column to the data block.
      def add_column(name, dtype, data)
        if @columns.empty?
          @num_rows = data.length
        elsif data.length != @num_rows
          raise ArgumentError, "Column '#{name}' has #{data.length} rows, expected #{@num_rows}"
        end

        @columns << Column.new(name, dtype, data)
      end

      # Get column by name.
      def get_column(name)
        @columns.find { |c| c.name == name }
      end

      # Get number of columns.
      def num_columns
        @columns.length
      end

      def to_h
        {
          num_rows: @num_rows,
          num_columns: num_columns,
          columns: @columns.map(&:to_h),
        }
      end
    end

    # MVCC version tracking for time travel.
    class VersionSnapshot
      attr_accessor :version_id, :timestamp, :block_offset, :row_count, :prev_version

      def initialize(version_id:, timestamp:, block_offset:, row_count:, prev_version: nil)
        @version_id = version_id
        @timestamp = timestamp
        @block_offset = block_offset
        @row_count = row_count
        @prev_version = prev_version
      end

      def to_h
        {
          version_id: @version_id,
          timestamp: @timestamp,
          block_offset: @block_offset,
          row_count: @row_count,
          prev_version: @prev_version,
        }
      end
    end

    # Partition evolution support.
    class PartitionSpec
      attr_accessor :spec_id, :columns, :transforms, :parent_spec_id

      def initialize(spec_id:, columns: [], transforms: [], parent_spec_id: nil)
        @spec_id = spec_id
        @columns = columns
        @transforms = transforms
        @parent_spec_id = parent_spec_id
      end

      def to_h
        {
          spec_id: @spec_id,
          columns: @columns,
          transforms: @transforms,
          parent_spec_id: @parent_spec_id,
        }
      end
    end

    # Row-level delete bitmap for soft deletes.
    class DeleteVector
      attr_accessor :bitmap, :cardinality, :timestamp

      def initialize(bitmap: '', cardinality: 0, timestamp: 0)
        @bitmap = bitmap
        @cardinality = cardinality
        @timestamp = timestamp
      end

      def to_h
        {
          bitmap: @bitmap,
          cardinality: @cardinality,
          timestamp: @timestamp,
        }
      end
    end

    # ─────────────────────────────────────────────────────────────────────────
    # ─────────────────────────────────────────────────────────────────────────
    # FFI BINDINGS — Fiddle-based, loads kore_ffi.dll at runtime
    # ─────────────────────────────────────────────────────────────────────────

    @_lib = nil

    class << self
      def load_library
        return @_lib if @_lib

        here = File.dirname(__FILE__)
        candidates = [
          File.join(here, '..', 'target', 'release', 'kore_ffi.dll'),    # Windows
          File.join(here, '..', 'target', 'release', 'libkore_ffi.so'),  # Linux
          File.join(here, '..', 'target', 'release', 'libkore_ffi.dylib'), # macOS
          'libkore_ffi.so', 'libkore_ffi.dylib', 'kore_ffi.dll',
        ]
        candidates.unshift(ENV['KORE_FFI_PATH']) if ENV['KORE_FFI_PATH']
        path = candidates.find { |c| File.exist?(c) }
        raise 'kore_ffi not found. Build: cargo build --release -p kore-ffi' unless path
        @_lib = Fiddle.dlopen(path)
      end

      def ffi_fn(name, ret, args)
        lib = load_library
        Fiddle::Function.new(lib[name.to_s], args, ret)
      end

      # ─────────────────────────────────────────────────────────────────────
      # HIGH-LEVEL API
      # ─────────────────────────────────────────────────────────────────────

      def crc32(data)
        fn = ffi_fn(:kore_crc32, Fiddle::TYPE_INT, [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])
        fn.call(data, data.bytesize) & 0xFFFF_FFFF
      end

      TYPE_NAMES = DataType.constants.to_h { |n| [DataType.const_get(n), n.to_s] }.freeze
      INT64_RANGE = (-(2**63))..(2**63 - 1)

      def type_name(dtype)
        TYPE_NAMES[dtype] || "unknown(#{dtype.inspect})"
      end

      def last_error
        p = ffi_fn(:kore_last_error, Fiddle::TYPE_VOIDP, []).call
        p.null? ? 'unknown error' : p.to_s
      end

      def u64
        -Fiddle::TYPE_LONG_LONG
      end

      # Validate and pack one column into [kind, buffers...]. Raises on anything
      # that cannot be stored exactly; never drops or coerces silently.
      def pack_column(col)
        name = col.name.to_s
        data = col.data
        unless data.is_a?(Array)
          raise UnsupportedColumnError, "column '#{name}': data must be an Array (got #{data.class})"
        end
        validity = data.map { |v| v.nil? ? 0 : 1 }
        vbuf = validity.all? { |x| x == 1 } ? nil : validity.pack('C*')
        case col.dtype
        when DataType::I64
          data.each_with_index do |v, i|
            next if v.nil?
            ok = v.is_a?(Integer) && INT64_RANGE.cover?(v)
            raise UnsupportedColumnError, "column '#{name}' (I64) row #{i}: not an int64 value (#{v.class})" unless ok
          end
          [:i64, data.map { |v| v || 0 }.pack('q*'), vbuf]
        when DataType::F64
          data.each_with_index do |v, i|
            next if v.nil?
            raise UnsupportedColumnError, "column '#{name}' (F64) row #{i}: not numeric (#{v.class})" unless v.is_a?(Numeric) && !v.is_a?(Complex)
          end
          [:f64, data.map { |v| v.nil? ? 0.0 : v.to_f }.pack('d*'), vbuf]
        when DataType::BOOL
          data.each_with_index do |v, i|
            next if v.nil?
            raise UnsupportedColumnError, "column '#{name}' (BOOL) row #{i}: not true/false (#{v.class})" unless v == true || v == false
          end
          [:bool, data.map { |v| v ? 1 : 0 }.pack('C*'), vbuf]
        when DataType::STR
          offsets = [0]
          bytes = String.new(encoding: Encoding::BINARY)
          data.each_with_index do |v, i|
            unless v.nil?
              raise UnsupportedColumnError, "column '#{name}' (STR) row #{i}: not a String (#{v.class})" unless v.is_a?(String)
              u = v.encode(Encoding::UTF_8)
              raise UnsupportedColumnError, "column '#{name}' (STR) row #{i}: invalid UTF-8" unless u.valid_encoding?
              bytes << u.b
            end
            raise UnsupportedColumnError, "column '#{name}' (STR): exceeds 4 GiB" if bytes.bytesize > 0xFFFF_FFFF
            offsets << bytes.bytesize
          end
          [:str, offsets.pack('L*'), bytes, vbuf]
        else
          raise UnsupportedColumnError,
                "column '#{name}' has type #{type_name(col.dtype)}, which the Ruby SDK cannot store " \
                '(supported: I64, F64, BOOL, STR); refusing to drop it'
        end
      end

      def write_file(path, data_block)
        # Pack everything first so a bad column fails before any file is touched.
        packed = data_block.columns.map { |c| [c, pack_column(c)] }
        nrows = data_block.num_rows

        block_new  = ffi_fn(:kore_block_new,  Fiddle::TYPE_VOIDP, [])
        block_free = ffi_fn(:kore_block_free, Fiddle::TYPE_VOID,  [Fiddle::TYPE_VOIDP])
        p4 = [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, u64]
        add = {
          i64: ffi_fn(:kore_block_add_i64_v,  Fiddle::TYPE_INT, p4),
          f64: ffi_fn(:kore_block_add_f64_v,  Fiddle::TYPE_INT, p4),
          bool: ffi_fn(:kore_block_add_bool_v, Fiddle::TYPE_INT, p4),
          str: ffi_fn(:kore_block_add_str_v, Fiddle::TYPE_INT,
                      [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP,
                       u64, Fiddle::TYPE_VOIDP, u64]),
        }
        # canonical kore-3 file (KORE2 envelope + kore-store version-3 payload), the Python default writer
        write_table = ffi_fn(:kore_write_table, Fiddle::TYPE_VOIDP, [Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT, Fiddle::TYPE_VOIDP])
        free_bytes = ffi_fn(:kore_free_bytes, Fiddle::TYPE_VOID, [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])

        handle = block_new.call
        raise "kore_block_new failed: #{last_error}" if handle.null?
        begin
          packed.each do |col, pk|
            name_ptr = Fiddle::Pointer[col.name.to_s + "\0"]
            n = col.data.length
            nullp = Fiddle::Pointer.new(0)
            rc =
              if pk[0] == :str
                _kind, offs, bytes, vbuf = pk
                add[:str].call(handle, name_ptr, Fiddle::Pointer[offs],
                               bytes.empty? ? nullp : Fiddle::Pointer[bytes], bytes.bytesize,
                               vbuf ? Fiddle::Pointer[vbuf] : nullp, n)
              else
                kind, buf, vbuf = pk
                add[kind].call(handle, name_ptr, buf.empty? ? Fiddle::Pointer[' ' * 8] : Fiddle::Pointer[buf],
                               vbuf ? Fiddle::Pointer[vbuf] : nullp, n)
              end
            raise "kore: adding column '#{col.name}' (#{type_name(col.dtype)}) failed: #{last_error}" unless rc == 0
          end
          raise "kore: block row count #{nrows} mismatch" if packed.any? && packed.first[0].data.length != nrows
          len_buf = Fiddle::Pointer.malloc(8)
          len_buf[0, 8] = [0].pack('Q')
          out = write_table.call(handle, 0, len_buf)
          raise "kore_write_table failed: #{last_error}" if out.null?
          out_len = len_buf.to_str(8).unpack1('Q')
          begin
            bytes = out.to_str(out_len)
          ensure
            free_bytes.call(out, out_len)
          end
          File.binwrite(path, bytes)
        ensure
          block_free.call(handle)
        end
      end

      def read_file(path)
        read_fn    = ffi_fn(:kore_read_table,     Fiddle::TYPE_VOIDP,
                            [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])
        block_free = ffi_fn(:kore_block_free,     Fiddle::TYPE_VOID,  [Fiddle::TYPE_VOIDP])
        num_rows   = ffi_fn(:kore_block_num_rows, Fiddle::TYPE_LONG_LONG, [Fiddle::TYPE_VOIDP])
        num_cols   = ffi_fn(:kore_block_num_cols, Fiddle::TYPE_INT,   [Fiddle::TYPE_VOIDP])
        col_name   = ffi_fn(:kore_block_col_name, Fiddle::TYPE_VOIDP, [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])
        col_type   = ffi_fn(:kore_block_col_type, Fiddle::TYPE_INT,   [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])
        free_str   = ffi_fn(:kore_free_string,    Fiddle::TYPE_VOID,  [Fiddle::TYPE_VOIDP])
        getv = [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, u64]
        get_i64 = ffi_fn(:kore_block_get_i64_v, Fiddle::TYPE_LONG_LONG, getv)
        get_f64 = ffi_fn(:kore_block_get_f64_v, Fiddle::TYPE_LONG_LONG, getv)
        get_bool = ffi_fn(:kore_block_get_bool_v, Fiddle::TYPE_LONG_LONG, getv)
        str_bytes = ffi_fn(:kore_block_str_bytes, Fiddle::TYPE_LONG_LONG, [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T])
        get_str = ffi_fn(:kore_block_get_str_v, Fiddle::TYPE_LONG_LONG,
                         [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP,
                          u64, Fiddle::TYPE_VOIDP])

        # The canonical reader decodes envelope + kore-3 (all transforms), raw kore-3 payloads and the
        # older native containers; every damaged or foreign file is an error, never partial data.
        file_bytes = File.binread(path)
        handle = read_fn.call(Fiddle::Pointer[file_bytes + "\0"], file_bytes.bytesize, Fiddle::Pointer.new(0), 0)
        raise "kore: cannot read #{path}: #{last_error}" if handle.null?
        begin
          nrows = num_rows.call(handle)
          ncols = num_cols.call(handle)
          block = DataBlock.new
          block.instance_variable_set(:@num_rows, nrows)

          ncols.times do |ci|
            name_ptr = col_name.call(handle, ci)
            raise "kore: column #{ci} has no readable name" if name_ptr.null?
            cname = name_ptr.to_s.dup.force_encoding(Encoding::UTF_8)
            free_str.call(name_ptr)

            vbuf = Fiddle::Pointer.malloc([nrows, 1].max)
            ty = col_type.call(handle, ci)
            case ty
            when 0, 1
              buf = Fiddle::Pointer.malloc([nrows, 1].max * 8)
              n = (ty.zero? ? get_i64 : get_f64).call(handle, ci, buf, vbuf, nrows)
              raise "kore: reading column '#{cname}' failed: #{last_error}" if n < 0
              vals = buf.to_str(n * 8).unpack((ty.zero? ? 'q' : 'd') + n.to_s)
              dtype = ty.zero? ? DataType::I64 : DataType::F64
            when 2
              buf = Fiddle::Pointer.malloc([nrows, 1].max)
              n = get_bool.call(handle, ci, buf, vbuf, nrows)
              raise "kore: reading column '#{cname}' failed: #{last_error}" if n < 0
              vals = buf.to_str(n).unpack("C#{n}").map { |x| x != 0 }
              dtype = DataType::BOOL
            when 3, 4
              total = str_bytes.call(handle, ci)
              raise "kore: reading column '#{cname}' failed: #{last_error}" if total < 0
              offs = Fiddle::Pointer.malloc((nrows + 1) * 4)
              bytes = Fiddle::Pointer.malloc([total, 1].max)
              n = get_str.call(handle, ci, offs, bytes, total, vbuf)
              raise "kore: reading column '#{cname}' failed: #{last_error}" if n < 0
              o = offs.to_str((n + 1) * 4).unpack("L#{n + 1}")
              all = total.zero? ? '' : bytes.to_str(total)
              vals = (0...n).map { |i| all.byteslice(o[i], o[i + 1] - o[i]).force_encoding(Encoding::UTF_8) }
              dtype = DataType::STR
            else
              raise UnsupportedColumnError, "column '#{cname}' has unknown native type code #{ty}; refusing to return lossy data"
            end
            if n.positive? || ty >= 2
              valid = vbuf.to_str(n).unpack("C#{n}")
              vals = vals.each_with_index.map { |v, i| valid[i].zero? ? nil : v }
            end
            block.add_column(cname, dtype, vals)
          end
          block
        ensure
          block_free.call(handle)
        end
      end

      def unsupported(name)
        raise NotImplementedError,
              "#{name} is not supported by the Ruby SDK (it is not bound to the native library yet)"
      end

      def read_at_version(_data, _timestamp)
        unsupported('read_at_version')
      end

      def encrypt_aes256(_password, _data)
        unsupported('encrypt_aes256')
      end

      def decrypt_aes256(_password, _encrypted_data)
        unsupported('decrypt_aes256')
      end

      def get_column_stats(_data, _column_name)
        unsupported('get_column_stats')
      end

      # Get Bloom filter for a column.
      def get_bloom_filter(_data, _column_name)
        unsupported('get_bloom_filter')
      end
    end

    # ─────────────────────────────────────────────────────────────────────────
    # VERSION
    # ─────────────────────────────────────────────────────────────────────────

    VERSION = '2.0.0'
  end

  # Convenience module-level API
  module_function

  def write_file(path, data)
    FileFormat.write_file(path, data)
  end

  def read_file(path)
    FileFormat.read_file(path)
  end

  def crc32(data)
    FileFormat.crc32(data)
  end

  def encrypt_aes256(password, data)
    FileFormat.encrypt_aes256(password, data)
  end

  def decrypt_aes256(password, data)
    FileFormat.decrypt_aes256(password, data)
  end
end
