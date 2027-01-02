//! u32 dictionary codes in memory, unchanged bytes on disk (docs/U32_CODES.md).

use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_store::{compress, dict::DictSet, CompactOptions, KoreReader, KoreWriter, RuleOptions, WriteOptions};

fn sd_block(rows: usize, distinct: usize) -> DataBlock {
    let codes: Vec<u32> =
        (0..rows).map(|i| if i % 13 == 5 { DICT_NULL } else { ((i * 7919) % distinct) as u32 }).collect();
    let dict: Vec<String> = (0..distinct).map(|i| format!("id-{i:06}")).collect();
    DataBlock {
        num_rows: rows,
        columns: vec![Column::int64("n", (0..rows as i64).map(Some).collect()), Column::str_dict("k", codes, dict)],
    }
}

fn plain_twin(b: &DataBlock) -> DataBlock {
    let columns = b
        .columns
        .iter()
        .map(|c| match &c.data {
            ColumnData::StrDict { .. } => Column::str_col(&c.name, c.data.dict_to_str_vec()),
            _ => c.clone(),
        })
        .collect();
    DataBlock { columns, num_rows: b.num_rows }
}

fn values(b: &DataBlock) -> Vec<Vec<Option<String>>> {
    b.columns
        .iter()
        .map(|c| {
            (0..c.data.len())
                .map(|i| match &c.data {
                    ColumnData::Int64(v) => v[i].map(|x| x.to_string()),
                    d => d.get_str(i).map(String::from),
                })
                .collect()
        })
        .collect()
}

type Writer = (&'static str, fn(&DataBlock) -> Vec<u8>);
const WRITERS: &[Writer] = &[
    ("v2", |b| KoreWriter::to_bytes(b)),
    ("v3", |b| KoreWriter::to_bytes_with(b, &WriteOptions::auto()).unwrap()),
    ("v3 plain", |b| KoreWriter::to_bytes_with(b, &WriteOptions::plain()).unwrap()),
    ("v4", |b| KoreWriter::to_bytes_compact(b, &CompactOptions::default()).unwrap()),
    ("v5", |b| KoreWriter::to_bytes_compact(b, &CompactOptions::default().with_compact_directory(true)).unwrap()),
    ("v6", |b| KoreWriter::to_bytes_rules(b, &RuleOptions::default()).unwrap()),
    ("rowgroups", |b| kore_store::rowgroups::write(b, 400).unwrap()),
];

#[test]
fn block_codes_are_narrowed_and_widened() {
    let codes = vec![1, 0, DICT_NULL, 254, 0];
    let dict: Vec<String> = (0..255).map(|i| format!("v{i}")).collect();
    assert!(compress::strdict_fits(&codes, &dict));
    let enc = compress::encode_strdict(&codes, &dict);
    assert_eq!(&enc[..2], &255u16.to_le_bytes());
    assert_eq!(&enc[enc.len() - 5..], &[1, 0, 0xFF, 254, 0]);
    let (back, d) = compress::decode_strdict(&enc, 5);
    assert_eq!(back, codes);
    assert_eq!(d, dict);
    // a code of 255 would be the null byte: does not fit
    assert!(!compress::strdict_fits(&[255], &(0..256).map(|i| i.to_string()).collect::<Vec<_>>()));
    // an unused dictionary tail is fine (the u8 build could hold it too)
    assert!(compress::strdict_fits(&[3, DICT_NULL], &(0..300).map(|i| i.to_string()).collect::<Vec<_>>()));
    assert!(!compress::strdict_fits(&[0], &["x".repeat(70_000)]));
}

#[test]
fn up_to_255_values_stay_a_dictionary_block() {
    for distinct in [1usize, 2, 254, 255] {
        let b = sd_block(1500, distinct);
        let bytes = KoreWriter::to_bytes(&b);
        // schema of column 2 ("k") after header 18, column 1 (2 + 1 + 1): name len 2, name 1, dtype
        assert_eq!(bytes[18 + 4 + 3], 5, "dtype StrDict, distinct {distinct}");
        let back = KoreReader::from_bytes(&bytes).unwrap();
        assert_eq!(back.columns[1].data, b.columns[1].data, "distinct {distinct}");
    }
}

#[test]
fn wider_dictionary_written_as_its_plain_text_twin() {
    for distinct in [256usize, 300, 5_000, 70_000] {
        let b = sd_block(distinct * 2 + 17, distinct);
        let twin = plain_twin(&b);
        for (name, w) in WRITERS {
            let bytes = w(&b);
            assert_eq!(bytes, w(&twin), "{name}, distinct {distinct}");
            let back = KoreReader::from_bytes(&bytes).unwrap();
            assert_eq!(values(&back), values(&b), "{name}, distinct {distinct}");
            let rows = KoreReader::from_bytes_rows_with_dicts(&bytes, None, 0..b.num_rows, &DictSet::new()).unwrap();
            assert_eq!(values(&rows), values(&b), "{name} rows, distinct {distinct}");
        }
    }
}
