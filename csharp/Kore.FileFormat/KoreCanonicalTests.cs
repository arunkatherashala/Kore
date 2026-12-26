// Exit tests S1-S5 (docs/reviews/PR_SDK_CANONICAL.md): canonical kore-3 read and write.
// UNVERIFIED until the SDK CI job has run them (no .NET toolchain on the build machine).
using Xunit;
using Kore;
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;

namespace Kore.Tests
{
    public class CanonicalTests
    {
        private static readonly string Root = FindRoot();
        private static string Canon => Path.Combine(Root, "tests", "fixtures", "canonical");
        private static string Conf2 => Path.Combine(Root, "tests", "conformance-v2");

        private static string FindRoot()
        {
            var d = new DirectoryInfo(AppContext.BaseDirectory);
            while (d != null && !Directory.Exists(Path.Combine(d.FullName, "tests", "fixtures", "canonical")))
                d = d.Parent;
            if (d == null) throw new InvalidOperationException("repository root (tests/fixtures/canonical) not found");
            return d.FullName;
        }

        private const ulong Offset = 0xcbf29ce484222325UL;
        private const ulong Prime = 0x100000001b3UL;

        private sealed class Fnv
        {
            public ulong H = Offset;
            public void Put(params byte[] bytes) { foreach (var b in bytes) H = (H ^ b) * Prime; }
            public void Put(byte[] bytes, int count) { for (int i = 0; i < count; i++) H = (H ^ bytes[i]) * Prime; }
            public void U64(ulong v) { for (int i = 0; i < 8; i++) Put((byte)(v >> (8 * i))); }
        }

        private static void PutF(Fnv h, double v)
        {
            h.Put(1);
            h.U64(double.IsNaN(v) ? 0x7FF8000000000001UL : (ulong)BitConverter.DoubleToInt64Bits(v));
        }

        /// <summary>'rows N;name type nulls hex;...' (FNV-1a 64 scheme of conformance/README.md)</summary>
        private static string Digest(KoreFileFormat.DataBlock b)
        {
            var parts = new List<string> { "rows " + b.NumRows };
            foreach (var c in b.Columns)
            {
                var h = new Fnv();
                int nulls = 0;
                string ty;
                switch (c.Data)
                {
                    case long[] a:
                        ty = "i64";
                        foreach (var v in a) { h.Put(1); h.U64((ulong)v); }
                        break;
                    case long?[] a:
                        ty = "i64";
                        foreach (var v in a) { if (v == null) { nulls++; h.Put(0); } else { h.Put(1); h.U64((ulong)v.Value); } }
                        break;
                    case double[] a:
                        ty = "f64";
                        foreach (var v in a) PutF(h, v);
                        break;
                    case double?[] a:
                        ty = "f64";
                        foreach (var v in a) { if (v == null) { nulls++; h.Put(0); } else PutF(h, v.Value); }
                        break;
                    case bool?[] a:
                        ty = "bool";
                        foreach (var v in a) { if (v == null) { nulls++; h.Put(0); } else { h.Put(1); h.Put((byte)(v.Value ? 1 : 0)); } }
                        break;
                    case string?[] a:
                        ty = "str";
                        foreach (var v in a)
                        {
                            if (v == null) { nulls++; h.Put(0); continue; }
                            var raw = Encoding.UTF8.GetBytes(v);
                            h.Put(1);
                            h.Put((byte)raw.Length, (byte)(raw.Length >> 8), (byte)(raw.Length >> 16), (byte)(raw.Length >> 24));
                            h.Put(raw, raw.Length);
                        }
                        break;
                    default:
                        throw new InvalidOperationException("unsupported column data " + c.Data?.GetType());
                }
                parts.Add($"{c.Name} {ty} {nulls} {h.H:x16}");
            }
            return string.Join(";", parts);
        }

        private static string UnescapeName(string s) =>
            Regex.Replace(s, @"\\(\\|x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8})", m =>
                m.Value == "\\\\" ? "\\" : char.ConvertFromUtf32(Convert.ToInt32(m.Value.Substring(2), 16)));

        private static Dictionary<string, string> ExpectedDigests(string file)
        {
            var res = new Dictionary<string, string>();
            string cur = "";
            foreach (var l in File.ReadAllText(file, Encoding.UTF8).Replace("\r\n", "\n").Split('\n'))
            {
                if (l.Length == 0 || l[0] == '#') continue;
                if (l.StartsWith("== ")) { cur = Regex.Split(l, @"\s+")[1]; res[cur] = ""; }
                else if (l.StartsWith("rows ")) res[cur] = l;
                else
                {
                    var f = Regex.Split(l, @"\s+");
                    res[cur] += ";" + UnescapeName(f[0]) + " " + f[1] + " " + f[2] + " " + f[3];
                }
            }
            return res;
        }

        private static List<Dictionary<string, string>> ReadTsv(string file)
        {
            var lines = File.ReadAllText(file, Encoding.UTF8).Replace("\r\n", "\n").Split('\n').Where(l => l.Length > 0).ToList();
            var head = lines[0].Split('\t');
            return lines.Skip(1).Select(l =>
            {
                var f = l.Split('\t');
                var m = new Dictionary<string, string>();
                for (int i = 0; i < head.Length; i++) m[head[i]] = i < f.Length ? f[i] : "";
                return m;
            }).ToList();
        }

        private static (bool ok, string text) Attempt(string file)
        {
            try { return (true, Digest(KoreFileFormat.ReadFile(file))); }
            catch (Exception e) { return (false, e.Message); }
        }

        // S1a / S4 (manifest rows)
        [Fact]
        public void ManifestRows()
        {
            var digests = ReadTsv(Path.Combine(Conf2, "digests.tsv")).ToDictionary(r => r["id"], r => r["digest"]);
            int checkedRows = 0;
            foreach (var row in ReadTsv(Path.Combine(Conf2, "manifest.tsv")))
            {
                var ideal = row["sdk"];
                if (ideal == "na") continue;
                var (ok, got) = Attempt(Path.Combine(Conf2, row["fixture"]));
                if (row["known_fail"].Split(',').Contains("sdk"))
                {
                    Assert.False(!ok && ideal == "refuse", $"{row["fixture"]}: known_fail sdk now refuses (XPASS), remove the entry");
                    continue;
                }
                switch (ideal)
                {
                    case "ok":
                        Assert.True(ok, $"{row["fixture"]}: expected to decode, got: {got}");
                        Assert.Equal(digests[row["digest"]], got);
                        break;
                    case "refuse":
                        Assert.False(ok, $"{row["fixture"]}: must refuse loudly");
                        break;
                    case "either":
                        if (ok) Assert.Equal(digests[row["digest"]], got);
                        break;
                    default:
                        Assert.Fail("bad sdk expectation " + ideal);
                        break;
                }
                checkedRows++;
            }
            Assert.True(checkedRows >= 28, $"only {checkedRows} manifest rows checked");
        }

        // S1b
        [Fact]
        public void CanonicalFixtureDigests()
        {
            int n = 0;
            foreach (var exp in new[] { Path.Combine(Canon, "expected.txt"), Path.Combine(Canon, "sdk", "expected.txt") })
            {
                foreach (var kv in ExpectedDigests(exp))
                {
                    var (ok, got) = Attempt(Path.Combine(Path.GetDirectoryName(exp)!, kv.Key));
                    Assert.True(ok, $"{kv.Key}: {got}");
                    Assert.Equal(kv.Value, got);
                    n++;
                }
            }
            Assert.True(n >= 11, $"only {n} fixtures checked");
        }

        // S4
        [Fact]
        public void RefusalFixturesRaise()
        {
            var files = Directory.GetFiles(Path.Combine(Canon, "refusals"), "*.kore");
            Assert.True(files.Length >= 6);
            foreach (var f in files)
            {
                var (ok, got) = Attempt(f);
                Assert.False(ok, $"{Path.GetFileName(f)} must refuse (decoded: {got.Substring(0, Math.Min(80, got.Length))})");
            }
        }

        private static KoreFileFormat.DataBlock StdBlock()
        {
            var b = new KoreFileFormat.DataBlock();
            double negZero = BitConverter.Int64BitsToDouble(long.MinValue);
            b.AddColumn("i", KoreFileFormat.DataType.I64, new List<long?> { 0, 1, null, -1, (1L << 53) + 1, long.MaxValue, long.MinValue });
            b.AddColumn("f", KoreFileFormat.DataType.F64, new List<double?> { 1.5, null, negZero, 3.141592653589793, 1e300, -2.5e-300, null });
            b.AddColumn("b", KoreFileFormat.DataType.BOOL, new List<bool?> { true, false, null, true, false, true, null });
            b.AddColumn("s", KoreFileFormat.DataType.STR, new List<string?> { "", "a", null, "h\u00e9llo \u20ac", "\u65e5\u672c\u8a9e", "line\nbreak", "x" });
            return b;
        }

        private static void AssertStd(KoreFileFormat.DataBlock r)
        {
            var want = StdBlock();
            Assert.Equal(7L, r.NumRows);
            Assert.Equal(want.Columns.Select(c => c.Name), r.Columns.Select(c => c.Name));
            Assert.Equal(want.Columns.Select(c => c.Type), r.Columns.Select(c => c.Type));
            Assert.Equal(new long?[] { 0, 1, null, -1, (1L << 53) + 1, long.MaxValue, long.MinValue }, (long?[])r.GetColumn("i").Data);
            var f = (double?[])r.GetColumn("f").Data;
            var wf = want.GetColumn("f").Data as List<double?>;
            for (int i = 0; i < 7; i++)
                Assert.Equal(wf![i].HasValue ? BitConverter.DoubleToInt64Bits(wf[i]!.Value) : (long?)null,
                             f[i].HasValue ? BitConverter.DoubleToInt64Bits(f[i]!.Value) : (long?)null);
            Assert.Equal(new bool?[] { true, false, null, true, false, true, null }, (bool?[])r.GetColumn("b").Data);
            Assert.Equal(new string?[] { "", "a", null, "h\u00e9llo \u20ac", "\u65e5\u672c\u8a9e", "line\nbreak", "x" }, (string?[])r.GetColumn("s").Data);
        }

        // S2 + S3 (SDK writes)
        [Fact]
        public void WriteIsCanonicalAndRoundTrips()
        {
            var p = Path.Combine(Path.GetTempPath(), "kore_canon_" + Guid.NewGuid().ToString("N") + ".kore");
            try
            {
                KoreFileFormat.WriteFile(p, StdBlock());
                var raw = File.ReadAllBytes(p);
                var head = Encoding.Latin1.GetString(raw, 0, Math.Min(raw.Length, 400));
                Assert.StartsWith("KORE2 offset=", head);
                Assert.Contains("# Layout: kore-3\n", head);
                AssertStd(KoreFileFormat.ReadFile(p));
                var outDir = Environment.GetEnvironmentVariable("KORE_SDK_OUT_DIR");
                if (!string.IsNullOrEmpty(outDir)) File.Copy(p, Path.Combine(outDir, "csharp_written.kore"), true);
            }
            finally { if (File.Exists(p)) File.Delete(p); }
        }

        // S3 (Python writes)
        [Fact]
        public void ReadsFileWrittenByPython() =>
            AssertStd(KoreFileFormat.ReadFile(Path.Combine(Canon, "sdk", "py_written.kore")));

        // S4: damaged copies of an SDK-written file are refused
        [Fact]
        public void DamagedSdkFileRefused()
        {
            var p = Path.Combine(Path.GetTempPath(), "kore_canon_" + Guid.NewGuid().ToString("N") + ".kore");
            try
            {
                KoreFileFormat.WriteFile(p, StdBlock());
                var raw = File.ReadAllBytes(p);
                File.WriteAllBytes(p, raw.Take(raw.Length - 9).ToArray());
                Assert.ThrowsAny<Exception>(() => KoreFileFormat.ReadFile(p));
                var bad = (byte[])raw.Clone();
                bad[bad.Length - 3] ^= 0xFF;
                File.WriteAllBytes(p, bad);
                Assert.ThrowsAny<Exception>(() => KoreFileFormat.ReadFile(p));
            }
            finally { if (File.Exists(p)) File.Delete(p); }
        }

        // S5
        [Fact]
        public void UnsupportedTypesStillRaiseAndCreateNoFile()
        {
            var p = Path.Combine(Path.GetTempPath(), "kore_canon_unsupported_" + Guid.NewGuid().ToString("N") + ".kore");
            var b = new KoreFileFormat.DataBlock();
            b.AddColumn("weird_col", KoreFileFormat.DataType.ARRAY, new List<long> { 1, 2 });
            var e = Assert.Throws<NotSupportedException>(() => KoreFileFormat.WriteFile(p, b));
            Assert.Contains("weird_col", e.Message);
            Assert.False(File.Exists(p));
        }
    }
}
