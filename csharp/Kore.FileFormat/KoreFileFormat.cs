using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace Kore
{
    /// <summary>
    /// KORE v2 columnar format - C# .NET bindings via P/Invoke.
    ///
    /// Features:
    ///   - Read/write KORE v2 binary files
    ///   - Target set of 11 ACID features (not all implemented; see README): CRC32, stats, ZSTD, nested types, Bloom filters,
    ///     AES-256-GCM encryption, schema evolution, append writes, MVCC/time travel,
    ///     partition evolution, row-level deletes
    ///   - Async I/O support (.NET 5+)
    ///   - Type-safe API
    /// </summary>
    public static class KoreFileFormat
    {
        private const string DllName = "kore_ffi";

#if NET6_0_OR_GREATER
        // KORE_FFI_PATH (full path of the native library) wins; otherwise the OS search path is used.
        static KoreFileFormat()
        {
            NativeLibrary.SetDllImportResolver(typeof(KoreFileFormat).Assembly, (name, asm, searchPath) =>
            {
                if (name != DllName) return IntPtr.Zero;
                var env = Environment.GetEnvironmentVariable("KORE_FFI_PATH");
                if (!string.IsNullOrEmpty(env) && File.Exists(env) && NativeLibrary.TryLoad(env, out var h)) return h;
                return IntPtr.Zero;
            });
        }
#endif

        // ─────────────────────────────────────────────────────────────────────────
        // P/INVOKE FFI DECLARATIONS
        // ─────────────────────────────────────────────────────────────────────────

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_crc32")]
        private static extern uint KoreCrc32(byte[] data, UIntPtr len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_new")]
        private static extern IntPtr KoreBlockNew();

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_free")]
        private static extern void KoreBlockFree(IntPtr block);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_f64")]
        private static extern int KoreBlockAddF64(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, double[] data, UIntPtr len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_i64")]
        private static extern int KoreBlockAddI64(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, long[] data, UIntPtr len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_write_file")]
        private static extern int KoreWriteFile(
            [MarshalAs(UnmanagedType.LPStr)] string path, IntPtr block);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_read_file")]
        private static extern IntPtr KoreReadFile(
            [MarshalAs(UnmanagedType.LPStr)] string path);

        // canonical kore-3: the complete file (KORE2 envelope + version-3 payload) as bytes, and the
        // canonical reader (envelope, raw payloads, older native containers; damaged files are errors)
        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_write_table")]
        private static extern IntPtr KoreWriteTable(IntPtr block, uint compat, out UIntPtr outLen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_read_table")]
        private static extern IntPtr KoreReadTable(byte[] data, UIntPtr len, IntPtr names, UIntPtr nNames);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_free_bytes")]
        private static extern void KoreFreeBytes(IntPtr ptr, UIntPtr len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_num_rows")]
        private static extern ulong KoreBlockNumRows(IntPtr block);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_num_cols")]
        private static extern uint KoreBlockNumCols(IntPtr block);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_col_name")]
        private static extern IntPtr KoreBlockColName(IntPtr block, UIntPtr idx);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_f64")]
        private static extern long KoreBlockGetF64(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string col, double[] outBuf, ulong maxlen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_col_type")]
        private static extern int KoreBlockColType(IntPtr block, UIntPtr idx);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_i64")]
        private static extern long KoreBlockGetI64(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string col, long[] outBuf, ulong maxlen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_free_string")]
        private static extern void KoreFreeString(IntPtr s);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_last_error")]
        private static extern IntPtr KoreLastError();

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_f64_v")]
        private static extern int KoreBlockAddF64V(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, double[] data, byte[]? validity, ulong len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_i64_v")]
        private static extern int KoreBlockAddI64V(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, long[] data, byte[]? validity, ulong len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_bool_v")]
        private static extern int KoreBlockAddBoolV(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, byte[] data, byte[]? validity, ulong len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_add_str_v")]
        private static extern int KoreBlockAddStrV(IntPtr block,
            [MarshalAs(UnmanagedType.LPStr)] string name, uint[] offsets, byte[]? bytes, ulong bytesLen,
            byte[]? validity, ulong len);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_f64_v")]
        private static extern long KoreBlockGetF64V(IntPtr block, UIntPtr idx, double[] outBuf, byte[] validityOut, ulong maxlen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_i64_v")]
        private static extern long KoreBlockGetI64V(IntPtr block, UIntPtr idx, long[] outBuf, byte[] validityOut, ulong maxlen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_bool_v")]
        private static extern long KoreBlockGetBoolV(IntPtr block, UIntPtr idx, byte[] outBuf, byte[] validityOut, ulong maxlen);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_str_bytes")]
        private static extern long KoreBlockStrBytes(IntPtr block, UIntPtr idx);

        [DllImport(DllName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "kore_block_get_str_v")]
        private static extern long KoreBlockGetStrV(IntPtr block, UIntPtr idx, uint[] offsetsOut, byte[] bytesOut,
            ulong bytesCap, byte[] validityOut);

        private static string LastError()
        {
            var p = KoreLastError();
            return p == IntPtr.Zero ? "unknown error" : (Marshal.PtrToStringAnsi(p) ?? "unknown error");
        }

        private static string DllPath()
        {
            // Search target/release/ relative to assembly location
            var here = System.IO.Path.GetDirectoryName(typeof(KoreFileFormat).Assembly.Location) ?? ".";
            var candidates = new[] {
                System.IO.Path.Combine(here, "..", "..", "..", "..", "target", "release", "kore_ffi.dll"),
                "kore_ffi.dll",
            };
            foreach (var c in candidates)
                if (System.IO.File.Exists(c)) return c;
            return "kore_ffi"; // let OS search PATH
        }

        // ─────────────────────────────────────────────────────────────────────────
        // DATA TYPES & ENUMS
        // ─────────────────────────────────────────────────────────────────────────

        /// <summary>
        /// KORE column data types (must match Rust DType enum).
        /// </summary>
        public enum DataType : byte
        {
            I64 = 1,        // 64-bit signed integer
            F64 = 2,        // 64-bit floating point
            BOOL = 3,       // Boolean
            STR = 4,        // UTF-8 string
            STR_DICT = 5,   // Dictionary-encoded string
            ARRAY = 6,      // Nested array
            STRUCT = 7,     // Nested struct
        }

        /// <summary>
        /// KORE compression codecs (must match Rust Compression enum).
        /// </summary>
        public enum Compression : byte
        {
            RAW = 0,        // No compression
            RLE = 1,        // Run-length encoding
            DELTA = 2,      // Delta encoding
            DICT = 3,       // Dictionary encoding
            NAN_RAW = 4,    // Special NaN handling
            DEFLATE = 5,    // Deflate/LZ4
            ZSTD = 6,       // ZSTD compression
        }

        // ─────────────────────────────────────────────────────────────────────────
        // CORE CLASSES
        // ─────────────────────────────────────────────────────────────────────────

        /// <summary>
        /// Column statistics for predicate pushdown optimization.
        /// </summary>
        public class ColumnStats
        {
            public long? MinValue { get; set; }
            public long? MaxValue { get; set; }
            public double? MinValueF { get; set; }
            public double? MaxValueF { get; set; }
            public long NullCount { get; set; }
            public long Cardinality { get; set; }
            public uint CRC32 { get; set; }
        }

        /// <summary>
        /// Single column in a data block.
        /// </summary>
        public class Column
        {
            public string Name { get; set; }
            public DataType Type { get; set; }
            public object Data { get; set; }  // List<long>, List<double>, List<bool>, List<string>
            public ColumnStats Stats { get; set; }

            public Column(string name, DataType type, object data, ColumnStats stats = null)
            {
                Name = name;
                Type = type;
                Data = data;
                Stats = stats;
            }
        }

        /// <summary>
        /// Multi-column data structure.
        /// </summary>
        public class DataBlock
        {
            public List<Column> Columns { get; private set; } = new List<Column>();
            public long NumRows { get; internal set; } = 0;

            /// <summary>
            /// Get number of columns.
            /// </summary>
            public int NumColumns => Columns.Count;

            /// <summary>
            /// Add a column to the data block.
            /// </summary>
            public void AddColumn<T>(string name, DataType type, List<T> data)
            {
                if (NumRows == 0)
                {
                    NumRows = data.Count;
                }
                else if (data.Count != NumRows)
                {
                    throw new ArgumentException(
                        $"Column '{name}' has {data.Count} rows, expected {NumRows}"
                    );
                }

                Columns.Add(new Column(name, type, data));
            }

            /// <summary>
            /// Get column by name.
            /// </summary>
            public Column GetColumn(string name)
            {
                foreach (var col in Columns)
                {
                    if (col.Name == name)
                        return col;
                }
                return null;
            }
        }

        /// <summary>
        /// MVCC version tracking for time travel queries.
        /// </summary>
        public class VersionSnapshot
        {
            public uint VersionId { get; set; }
            public ulong Timestamp { get; set; }
            public ulong BlockOffset { get; set; }
            public ulong RowCount { get; set; }
            public uint? PrevVersion { get; set; }
        }

        /// <summary>
        /// Partition evolution support.
        /// </summary>
        public class PartitionSpec
        {
            public ushort SpecId { get; set; }
            public ushort[] Columns { get; set; }
            public string[] Transforms { get; set; }
            public ushort? ParentSpecId { get; set; }
        }

        /// <summary>
        /// Row-level delete bitmap for soft deletes.
        /// </summary>
        public class DeleteVector
        {
            public byte[] Bitmap { get; set; }
            public uint Cardinality { get; set; }
            public ulong Timestamp { get; set; }
        }

        // ─────────────────────────────────────────────────────────────────────────
        // HIGH-LEVEL API
        // ─────────────────────────────────────────────────────────────────────────

        /// <summary>
        /// Compute CRC32 checksum.
        /// </summary>
        public static uint CRC32(byte[] data)
        {
            if (data == null || data.Length == 0)
                return 0;

            return KoreCrc32(data, (UIntPtr)data.Length);
        }

        /// <summary>
        /// Convert column data to T[] if (and only if) it is exactly that (array or IList of T).
        /// Returns null otherwise. This accepts what DataBlock.AddColumn&lt;T&gt;(List&lt;T&gt;) stores.
        /// </summary>
        private static T[]? AsArray<T>(object? data)
        {
            if (data is T[] arr) return arr;
            if (data is IList<T> list)
            {
                var copy = new T[list.Count];
                list.CopyTo(copy, 0);
                return copy;
            }
            return null;
        }

        private static readonly UTF8Encoding StrictUtf8 = new UTF8Encoding(false, true);

        /// <summary>One validated column in the layout the native library takes.</summary>
        private sealed class Packed
        {
            public DataType Type;
            public long[]? I64;
            public double[]? F64;
            public byte[]? Bools;
            public uint[]? Offsets;
            public byte[]? Bytes;
            public byte[]? Validity;   // null when no value is null
            public int Rows;
        }

        private static byte[]? ValidityOf(bool[] isNull)
        {
            bool any = false;
            foreach (var n in isNull) if (n) { any = true; break; }
            if (!any) return null;
            var v = new byte[isNull.Length];
            for (int i = 0; i < v.Length; i++) v[i] = (byte)(isNull[i] ? 0 : 1);
            return v;
        }

        /// <summary>
        /// Validate and pack one column; throws NotSupportedException naming the column and type
        /// for anything that cannot be stored exactly. Nothing is ever silently dropped.
        /// Storable data: I64 long[]/List&lt;long&gt;, F64 double[]/List&lt;double&gt;,
        /// BOOL bool?[] / List&lt;bool?&gt; / bool[], STR string[] / List&lt;string&gt; (null = null row).
        /// </summary>
        private static Packed Pack(Column col)
        {
            var p = new Packed { Type = col.Type };
            string held = col.Data?.GetType().Name ?? "null";
            switch (col.Type)
            {
                case DataType.I64:
                {
                    var a = AsArray<long>(col.Data);
                    if (a != null) { p.I64 = a; p.Rows = a.Length; break; }
                    var nn = AsArray<long?>(col.Data);
                    if (nn == null)
                        throw new NotSupportedException(
                            $"column '{col.Name}' is declared I64 but holds {held}; expected long[], long?[] or a List of them");
                    p.I64 = new long[nn.Length];
                    var nulls = new bool[nn.Length];
                    for (int i = 0; i < nn.Length; i++)
                    {
                        if (nn[i] == null) nulls[i] = true;
                        else p.I64[i] = nn[i]!.Value;
                    }
                    p.Validity = ValidityOf(nulls);
                    p.Rows = nn.Length;
                    break;
                }
                case DataType.F64:
                {
                    var a = AsArray<double>(col.Data);
                    if (a != null) { p.F64 = a; p.Rows = a.Length; break; }
                    var nn = AsArray<double?>(col.Data);
                    if (nn == null)
                        throw new NotSupportedException(
                            $"column '{col.Name}' is declared F64 but holds {held}; expected double[], double?[] or a List of them");
                    p.F64 = new double[nn.Length];
                    var nulls = new bool[nn.Length];
                    for (int i = 0; i < nn.Length; i++)
                    {
                        if (nn[i] == null) nulls[i] = true;
                        else p.F64[i] = nn[i]!.Value;
                    }
                    p.Validity = ValidityOf(nulls);
                    p.Rows = nn.Length;
                    break;
                }
                case DataType.BOOL:
                {
                    var n = AsArray<bool?>(col.Data);
                    if (n == null)
                    {
                        var plain = AsArray<bool>(col.Data);
                        if (plain == null)
                            throw new NotSupportedException(
                                $"column '{col.Name}' is declared BOOL but holds {held}; expected bool[], bool?[] or a List of them");
                        n = Array.ConvertAll(plain, x => (bool?)x);
                    }
                    p.Rows = n.Length;
                    p.Bools = new byte[n.Length];
                    var nulls = new bool[n.Length];
                    for (int i = 0; i < n.Length; i++)
                    {
                        if (n[i] == null) nulls[i] = true;
                        else p.Bools[i] = (byte)(n[i]!.Value ? 1 : 0);
                    }
                    p.Validity = ValidityOf(nulls);
                    break;
                }
                case DataType.STR:
                {
                    var a = AsArray<string?>(col.Data);
                    if (a == null)
                        throw new NotSupportedException(
                            $"column '{col.Name}' is declared STR but holds {held}; expected string[] or List<string>");
                    p.Rows = a.Length;
                    p.Offsets = new uint[a.Length + 1];
                    var nulls = new bool[a.Length];
                    var ms = new MemoryStream();
                    for (int i = 0; i < a.Length; i++)
                    {
                        if (a[i] == null) nulls[i] = true;
                        else
                        {
                            byte[] b;
                            try { b = StrictUtf8.GetBytes(a[i]!); }
                            catch (EncoderFallbackException)
                            {
                                throw new NotSupportedException($"column '{col.Name}' (STR) row {i}: invalid UTF-8");
                            }
                            ms.Write(b, 0, b.Length);
                        }
                        if (ms.Length > uint.MaxValue)
                            throw new NotSupportedException($"column '{col.Name}' (STR): exceeds 4 GiB");
                        p.Offsets[i + 1] = (uint)ms.Length;
                    }
                    p.Bytes = ms.Length == 0 ? null : ms.ToArray();
                    p.Validity = ValidityOf(nulls);
                    break;
                }
                default:
                    throw new NotSupportedException(
                        $"column '{col.Name}' has type {col.Type}, which the C# SDK cannot store (supported: I64, F64, BOOL, STR); refusing to drop it");
            }
            if (p.Rows == 0)
                throw new NotSupportedException($"column '{col.Name}' ({col.Type}): empty columns are not supported");
            return p;
        }

        /// <summary>Write DataBlock to KORE binary file via P/Invoke kore-ffi. UNVERIFIED until the SDK CI job has run it.</summary>
        public static void WriteFile(string path, DataBlock data)
        {
            if (data == null) throw new ArgumentNullException(nameof(data));
            var packed = new List<Packed>();
            foreach (var col in data.Columns) packed.Add(Pack(col)); // validate before touching the file

            var handle = KoreBlockNew();
            if (handle == IntPtr.Zero) throw new InvalidOperationException($"kore_block_new failed: {LastError()}");
            try
            {
                for (int i = 0; i < packed.Count; i++)
                {
                    var col = data.Columns[i];
                    var p = packed[i];
                    ulong n = (ulong)p.Rows;
                    int rc;
                    switch (p.Type)
                    {
                        case DataType.F64: rc = KoreBlockAddF64V(handle, col.Name, p.F64!, p.Validity, n); break;
                        case DataType.I64: rc = KoreBlockAddI64V(handle, col.Name, p.I64!, p.Validity, n); break;
                        case DataType.BOOL: rc = KoreBlockAddBoolV(handle, col.Name, p.Bools!, p.Validity, n); break;
                        default:
                            rc = KoreBlockAddStrV(handle, col.Name, p.Offsets!, p.Bytes,
                                (ulong)(p.Bytes?.Length ?? 0), p.Validity, n);
                            break;
                    }
                    if (rc != 0)
                        throw new IOException($"adding column '{col.Name}' ({col.Type}) failed (rc={rc}): {LastError()}");
                }
                var ptr = KoreWriteTable(handle, 0, out UIntPtr outLen);
                if (ptr == IntPtr.Zero) throw new IOException($"kore_write_table failed: {LastError()}");
                byte[] bytes;
                try
                {
                    bytes = new byte[checked((int)outLen.ToUInt64())];
                    Marshal.Copy(ptr, bytes, 0, bytes.Length);
                }
                finally { KoreFreeBytes(ptr, outLen); }
                File.WriteAllBytes(path, bytes);
            }
            finally { KoreBlockFree(handle); }
        }

        /// <summary>
        /// Read KORE binary file into DataBlock via P/Invoke kore-ffi. I64 gives long[], F64 double[],
        /// BOOL bool?[], STR string?[] (null = null row). A numeric column that contains a null comes back as
        /// long?[] / double?[] (long[] / double[] when it has none); any other column type throws instead of being skipped.
        /// The file is decoded by the canonical reader; a damaged or foreign file throws IOException.
        /// </summary>
        public static DataBlock ReadFile(string path)
        {
            if (string.IsNullOrEmpty(path)) throw new ArgumentNullException(nameof(path));

            var fileBytes = File.ReadAllBytes(path);
            if (fileBytes.Length == 0) throw new IOException($"kore: cannot read {path}: empty file");
            var handle = KoreReadTable(fileBytes, (UIntPtr)fileBytes.Length, IntPtr.Zero, UIntPtr.Zero);
            if (handle == IntPtr.Zero) throw new IOException($"kore: cannot read {path}: {LastError()}");
            try
            {
                ulong nrows = KoreBlockNumRows(handle);
                uint  ncols = KoreBlockNumCols(handle);
                var block = new DataBlock { NumRows = (long)nrows };
                int cap = (int)Math.Max(nrows, 1UL);

                for (uint ci = 0; ci < ncols; ci++)
                {
                    var rawName = KoreBlockColName(handle, (UIntPtr)ci);
                    if (rawName == IntPtr.Zero)
                        throw new IOException($"column {ci} has no readable name");
                    var colName = Marshal.PtrToStringUTF8(rawName) ?? "";
                    KoreFreeString(rawName);

                    var idx = (UIntPtr)ci;
                    int ty = KoreBlockColType(handle, idx); // 0 i64, 1 f64, 2 bool, 3 str, 4 str-dict
                    var valid = new byte[cap];
                    if (ty == 1)
                    {
                        var vals = new double[cap];
                        long n = KoreBlockGetF64V(handle, idx, vals, valid, nrows);
                        CheckRead(colName, "F64", n);
                        Array.Resize(ref vals, (int)n);
                        if (AnyNull(valid, n))
                        {
                            var nv = new double?[n];
                            for (int i = 0; i < n; i++) nv[i] = valid[i] == 0 ? (double?)null : vals[i];
                            block.Columns.Add(new Column(colName, DataType.F64, nv));
                        }
                        else block.Columns.Add(new Column(colName, DataType.F64, vals));
                    }
                    else if (ty == 0)
                    {
                        var vals = new long[cap];
                        long n = KoreBlockGetI64V(handle, idx, vals, valid, nrows);
                        CheckRead(colName, "I64", n);
                        Array.Resize(ref vals, (int)n);
                        if (AnyNull(valid, n))
                        {
                            var nv = new long?[n];
                            for (int i = 0; i < n; i++) nv[i] = valid[i] == 0 ? (long?)null : vals[i];
                            block.Columns.Add(new Column(colName, DataType.I64, nv));
                        }
                        else block.Columns.Add(new Column(colName, DataType.I64, vals));
                    }
                    else if (ty == 2)
                    {
                        var raw = new byte[cap];
                        long n = KoreBlockGetBoolV(handle, idx, raw, valid, nrows);
                        CheckRead(colName, "BOOL", n);
                        var vals = new bool?[n];
                        for (int i = 0; i < n; i++) vals[i] = valid[i] == 0 ? (bool?)null : raw[i] != 0;
                        block.Columns.Add(new Column(colName, DataType.BOOL, vals));
                    }
                    else if (ty == 3 || ty == 4)
                    {
                        long total = KoreBlockStrBytes(handle, idx);
                        if (total < 0) throw new IOException($"reading column '{colName}' (STR) failed: {LastError()}");
                        var offs = new uint[nrows + 1];
                        var bytes = new byte[Math.Max(total, 1)];
                        long n = KoreBlockGetStrV(handle, idx, offs, bytes, (ulong)total, valid);
                        CheckRead(colName, "STR", n);
                        var vals = new string?[n];
                        for (int i = 0; i < n; i++)
                            vals[i] = valid[i] == 0 ? null : Encoding.UTF8.GetString(bytes, (int)offs[i], (int)(offs[i + 1] - offs[i]));
                        block.Columns.Add(new Column(colName, DataType.STR, vals));
                    }
                    else
                    {
                        throw new NotSupportedException(
                            $"column '{colName}' has unknown native type code {ty}; refusing to return lossy data");
                    }
                }
                return block;
            }
            finally { KoreBlockFree(handle); }
        }

        private static void CheckRead(string col, string tn, long n)
        {
            if (n < 0) throw new IOException($"reading column '{col}' ({tn}) failed: {LastError()}");
        }

        private static bool AnyNull(byte[] valid, long n)
        {
            for (long i = 0; i < n; i++) if (valid[i] == 0) return true;
            return false;
        }

        private static NotImplementedException Unsupported(string name) =>
            new NotImplementedException($"{name} is not supported by the C# SDK (it is not bound to the native library yet)");

        /// <summary>
        /// Read KORE data at specific version (time travel).
        /// </summary>
        public static DataBlock ReadAtVersion(byte[] data, ulong timestamp)
        {
            throw Unsupported("ReadAtVersion");
        }

        /// <summary>
        /// Encrypt data with AES-256-GCM.
        /// </summary>
        public static byte[] EncryptAES256(string password, byte[] data)
        {
            throw Unsupported("EncryptAES256");
        }

        /// <summary>
        /// Decrypt data with AES-256-GCM.
        /// </summary>
        public static byte[] DecryptAES256(string password, byte[] encryptedData)
        {
            throw Unsupported("DecryptAES256");
        }

        /// <summary>
        /// Get statistics for a column.
        /// </summary>
        public static ColumnStats GetColumnStats(byte[] data, string columnName)
        {
            throw Unsupported("GetColumnStats");
        }

        /// <summary>
        /// Get Bloom filter for a column.
        /// </summary>
        public static byte[] GetBloomFilter(byte[] data, string columnName)
        {
            throw Unsupported("GetBloomFilter");
        }

        // ─────────────────────────────────────────────────────────────────────────
        // VERSION
        // ─────────────────────────────────────────────────────────────────────────

        /// <summary>
        /// Library version (must match Rust kore crate version).
        /// </summary>
        public const string Version = "2.0.0";
    }
}
