# kore_fileformat

> **DEPRECATED.** This crate is deprecated in favour of `kore-store` and the
> canonical KORE format (see `docs/SPECIFICATION.md`).
>
> **Files written by this crate are NOT interchangeable with canonical KORE
> files**, even though both start with the `KORE` magic and say "version 2":
>
> - dtype codes 1 and 2 are swapped: this crate uses `F64=1, I64=2`; canonical
>   uses `I64=1, F64=2`. Code 3 also differs: `Str` here, `Bool` canonical
>   (canonical `Str` is 4).
> - The layouts differ: this crate writes a flat `[magic][version][n_cols]`
>   header, per-column `[dtype][name_len u8][name][n_rows u64][n_rows * 8-byte values]`
>   and a trailing CRC32; the canonical format has its own header, row groups,
>   compression codes and stats sections.
>
> A canonical reader will misread (or reject) files from this crate, and the
> reverse. Existing files stay readable by this crate. No new features will be
> added; only security and bug fixes. See
> `docs/reviews/DEPRECATION_STANDALONE_CRATE.md` for migration steps.


**Version 1.7.30** (deprecated) | [crates.io](https://crates.io/crates/kore_fileformat) | [GitHub](https://github.com/arunkatherashala/Kore)

Pure Rust, zero-dependency implementation of the KORE columnar binary format.

## Install

```toml
[dependencies]
kore_fileformat = "1.7.30"
```

## Quick Start

```rust
use kore_fileformat::{DataBlock, DataType, write_file, read_file};

// Write
let mut block = DataBlock::new();
block.add_column("price", DataType::F64, vec![10.5f64.to_bits(), 20.0f64.to_bits()]);
block.add_column("qty",   DataType::I64, vec![100, 200]);
write_file("data.kore", &block).unwrap();

// Read
let result = read_file("data.kore").unwrap();
assert_eq!(result.num_rows(), 2);
let col = result.column("price").unwrap();
assert_eq!(f64::from_bits(col.values[0]), 10.5);
```

## CRC32

```rust
let checksum = kore_fileformat::crc32(b"hello kore");
println!("{checksum:#010x}");
```

## Features
- Read/write `.kore` binary files
- CRC32 integrity verification
- F64 and I64 column types
- Zero external dependencies
- `no_std` compatible (feature planned)
