
### uniform text, N=10,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 1,618,643 [1,618,643-1,618,643] | 985,323 [985,317-985,333] | 0.61 [0.61-0.61] |
| file count | files | 32.0 [32.0-32.0] | 32.0 [32.0-32.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 1,547,358 [1,547,358-1,547,358] | 903,578 [903,574-903,588] | 0.58 [0.58-0.58] |
| size: revisions dir | bytes | 36,282 [36,282-36,282] | 45,551 [45,545-45,561] | 1.26 [1.26-1.26] |
| size: MANIFEST | bytes | 6,804 [6,804-6,804] | 6,804 [6,804-6,804] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 39,400 [34,693-41,365] | 28,119 [12,563-35,309] | 0.70 [0.32-1.01] |
| open (verify all segments) | ms | 36.8 [31.7-43.3] | 48.3 [40.0-111.6] | 1.38 [1.08-3.34] |
| verify() | ms | 30.8 [27.3-38.9] | 46.0 [38.6-63.4] | 1.41 [1.12-2.06] |
| has_event per op | us | 0.041 [0.034-0.046] | 0.042 [0.036-0.047] | 0.95 [0.91-1.38] |
| id lookup, native scan per op | us | 24.4 [19.9-33.6] | 28.4 [22.5-78.7] | 1.13 [0.85-3.94] |
| id lookup, SQL registered per op | us | 17,557 [13,534-28,464] | 13,885 [13,397-18,595] | 0.92 [0.47-1.06] |
| register_into (snapshot->SQL) | ms | 9.225 [6.564-10.9] | 9.044 [8.671-10.4] | 0.94 [0.89-1.56] |
| range agg, SQL registered | ms | 17.3 [12.9-23.3] | 15.4 [13.3-16.0] | 0.88 [0.69-1.03] |
| range agg, native loop | ms | 0.286 [0.174-0.405] | 0.164 [0.139-0.313] | 0.77 [0.43-0.93] |
| full agg, SQL registered | ms | 8.234 [5.737-10.1] | 7.234 [6.606-8.225] | 0.87 [0.82-1.15] |
| single-event commit (b=1) | ms | 14.6 [11.7-14.7] | 16.4 [12.9-21.7] | 1.13 [1.00-1.48] |
| 1000-event commit | ms | 21.3 [16.1-21.7] | 24.0 [17.6-43.4] | 1.13 [0.97-2.00] |
| as-of v1: open_at | ms | 3.697 [1.504-4.082] | 3.727 [3.253-4.314] | 1.17 [0.92-2.16] |
| as-of v1: open_at+register+queries | ms | 5.765 [3.070-6.332] | 5.474 [5.366-5.992] | 1.04 [0.86-1.75] |
| as-of v10: open_at | ms | 30.8 [22.4-35.7] | 36.4 [35.6-55.0] | 1.30 [1.15-1.63] |
| as-of v10: open_at+register+queries | ms | 51.9 [39.7-62.0] | 57.6 [53.5-77.2] | 1.12 [0.96-1.35] |
| as-of v5: open_at | ms | 16.2 [9.598-17.8] | 18.3 [17.0-23.0] | 1.16 [1.02-1.78] |
| as-of v5: open_at+register+queries | ms | 28.4 [17.5-29.9] | 27.5 [25.2-34.5] | 1.05 [0.92-1.44] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v1: snapshot_hash (manifest-level) old=63e315842127e053/7706c644db7de7e9/8644e3 new=4e9c4423f0aef680/8631415ef6336bbe/b5822d (differs by construction: segment bytes differ)
- asof v10: check EQUAL, events_in_snapshot [10000]
- asof v10: snapshot_hash (manifest-level) old=3271bc96b18b5352/69f3687df96a87d7/7bda5a new=8324a681204f4904/9ae292d37c19e4b7/ae33b3 (differs by construction: segment bytes differ)
- asof v5: check EQUAL, events_in_snapshot [5000]
- asof v5: snapshot_hash (manifest-level) old=35a6553fd5d62c47/3bbc958b9ff614f7/ac6b23 new=03c6b027f8cbf621/266bd5f3cf3f04aa/663fbb (differs by construction: segment bytes differ)
- tamper old: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 10, 'events:verify_detected': 455, 'revision_causes:verify_detected': 30, 'revisions:verify_detected': 5}
- tamper new: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 4, 'events:verify_detected': 467, 'revision_causes:verify_detected': 9, 'revisions:verify_detected': 20}
- re-ingest old: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.057; revisions replay new versions=[10]
- re-ingest new: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.042; revisions replay new versions=[10]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 161.9, new 98.5

### uniform text, N=100,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 16,177,799 [16,177,799-16,177,799] | 9,892,327 [9,892,144-9,892,399] | 0.61 [0.61-0.61] |
| file count | files | 302.0 [302.0-302.0] | 302.0 [302.0-302.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 15,408,127 [15,408,127-15,408,127] | 9,026,115 [9,026,023-9,026,176] | 0.59 [0.59-0.59] |
| size: revisions dir | bytes | 423,892 [423,892-423,892] | 511,371 [511,248-511,374] | 1.21 [1.21-1.21] |
| size: MANIFEST | bytes | 64,765 [64,765-64,765] | 64,765 [64,765-64,765] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 25,582 [19,674-30,674] | 14,432 [11,626-28,869] | 0.60 [0.48-0.95] |
| open (verify all segments) | ms | 497.1 [284.5-772.1] | 1,533 [436.8-2,142] | 1.99 [1.05-6.30] |
| verify() | ms | 487.8 [214.6-593.9] | 1,230 [359.8-1,426] | 2.20 [0.92-6.06] |
| has_event per op | us | 0.044 [0.031-0.049] | 0.048 [0.040-0.057] | 0.98 [0.91-1.84] |
| id lookup, native scan per op | us | 1,308 [699.0-2,155] | 1,319 [786.3-1,821] | 0.86 [0.70-1.89] |
| id lookup, SQL registered per op | us | 130,725 [123,313-342,777] | 264,068 [109,192-427,278] | 1.02 [0.77-3.37] |
| register_into (snapshot->SQL) | ms | 146.0 [78.8-213.1] | 127.5 [89.7-173.6] | 0.81 [0.66-1.49] |
| range agg, SQL registered | ms | 96.6 [84.1-210.2] | 132.3 [86.9-207.3] | 0.99 [0.90-2.06] |
| range agg, native loop | ms | 3.583 [3.330-5.973] | 4.451 [3.015-5.533] | 0.93 [0.88-1.34] |
| full agg, SQL registered | ms | 75.0 [62.2-147.0] | 112.1 [60.7-124.1] | 0.98 [0.82-1.52] |
| single-event commit (b=1) | ms | 30.8 [24.6-36.4] | 34.0 [23.2-39.5] | 1.10 [0.90-1.22] |
| 1000-event commit | ms | 35.9 [28.7-43.4] | 45.3 [32.5-91.8] | 1.26 [1.13-2.11] |
| as-of v1: open_at | ms | 2.221 [1.599-4.212] | 10.2 [4.444-28.0] | 3.57 [2.50-12.62] |
| as-of v1: open_at+register+queries | ms | 3.645 [2.856-7.574] | 12.9 [6.324-30.4] | 2.58 [2.04-8.35] |
| as-of v100: open_at | ms | 281.3 [244.7-611.5] | 1,274 [438.3-1,602] | 2.15 [1.67-4.53] |
| as-of v100: open_at+register+queries | ms | 557.7 [467.0-1,134] | 1,689 [635.5-2,100] | 1.85 [1.34-3.03] |
| as-of v50: open_at | ms | 131.5 [100.7-303.5] | 458.2 [211.4-583.2] | 2.41 [1.92-3.48] |
| as-of v50: open_at+register+queries | ms | 240.4 [206.0-503.1] | 656.2 [310.5-771.8] | 1.68 [1.50-2.73] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v1: snapshot_hash (manifest-level) old=2dd3ddfc5195bf52/3288a1ccb3db41ab/3ed23f new=157b8e5ba2bfb26c/2582bbe1ba4801d4/270086 (differs by construction: segment bytes differ)
- asof v100: check EQUAL, events_in_snapshot [100000]
- asof v100: snapshot_hash (manifest-level) old=08e2c44fe22ff4d0/2d7a7604f420c69d/659a34 new=581323f2810bd850/599da97fb6c8b64c/7e0d9c (differs by construction: segment bytes differ)
- asof v50: check EQUAL, events_in_snapshot [50000]
- asof v50: snapshot_hash (manifest-level) old=3985d4da3f2f1355/9f89200396225a58/ac5e23 new=12a742aeb25edb9a/57f6be078b5b4167/de1fe1 (differs by construction: segment bytes differ)
- tamper old: trials=200, detected by verify=200, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 195, 'revisions:verify_detected': 5}
- tamper new: trials=200, detected by verify=200, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 2, 'events:verify_detected': 183, 'revision_causes:verify_detected': 7, 'revisions:verify_detected': 8}
- re-ingest old: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=1.832; revisions replay new versions=[100]
- re-ingest new: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=3.265; revisions replay new versions=[100]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 161.8, new 98.9

### realistic text, N=10,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 2,275,960 [2,275,960-2,275,960] | 1,238,639 [1,238,629-1,238,642] | 0.54 [0.54-0.54] |
| file count | files | 32.0 [32.0-32.0] | 32.0 [32.0-32.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 2,204,656 [2,204,656-2,204,656] | 1,157,020 [1,157,020-1,157,020] | 0.52 [0.52-0.52] |
| size: revisions dir | bytes | 36,301 [36,301-36,301] | 45,425 [45,415-45,428] | 1.25 [1.25-1.25] |
| size: MANIFEST | bytes | 6,804 [6,804-6,804] | 6,804 [6,804-6,804] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 28,273 [17,942-31,970] | 11,050 [7,992-13,253] | 0.35 [0.28-0.74] |
| open (verify all segments) | ms | 68.8 [54.7-89.3] | 160.7 [132.4-253.0] | 2.71 [1.50-3.68] |
| verify() | ms | 54.1 [48.1-71.5] | 134.7 [119.2-222.5] | 2.70 [1.68-3.56] |
| has_event per op | us | 0.047 [0.043-0.053] | 0.048 [0.042-0.050] | 1.00 [0.86-1.12] |
| id lookup, native scan per op | us | 37.4 [22.9-79.6] | 36.2 [24.6-62.6] | 0.93 [0.45-1.67] |
| id lookup, SQL registered per op | us | 26,026 [24,270-40,699] | 29,547 [27,476-37,172] | 1.12 [0.90-1.31] |
| register_into (snapshot->SQL) | ms | 14.9 [12.7-35.2] | 19.9 [15.0-24.8] | 1.18 [0.57-1.67] |
| range agg, SQL registered | ms | 20.7 [18.3-28.0] | 24.1 [21.7-32.0] | 1.19 [0.88-1.55] |
| range agg, native loop | ms | 0.384 [0.187-0.564] | 0.182 [0.171-0.256] | 0.47 [0.33-1.36] |
| full agg, SQL registered | ms | 9.965 [9.482-12.9] | 12.2 [10.7-12.7] | 1.11 [0.98-1.29] |
| single-event commit (b=1) | ms | 15.3 [14.6-16.4] | 22.3 [21.0-33.1] | 1.43 [1.41-2.26] |
| 1000-event commit | ms | 22.8 [18.4-24.1] | 33.8 [30.4-92.3] | 1.48 [1.33-3.88] |
| as-of v1: open_at | ms | 4.874 [3.276-9.936] | 24.1 [8.342-77.1] | 4.73 [0.84-23.52] |
| as-of v1: open_at+register+queries | ms | 7.781 [5.844-37.8] | 26.1 [10.3-79.0] | 3.35 [0.27-13.51] |
| as-of v10: open_at | ms | 67.9 [46.4-84.3] | 153.1 [134.3-513.5] | 3.30 [1.59-7.17] |
| as-of v10: open_at+register+queries | ms | 112.5 [89.2-115.7] | 198.7 [167.5-646.9] | 2.23 [1.48-5.59] |
| as-of v5: open_at | ms | 22.6 [20.1-40.1] | 101.2 [94.8-262.0] | 4.73 [2.86-6.53] |
| as-of v5: open_at+register+queries | ms | 38.6 [36.2-61.0] | 116.5 [106.5-316.1] | 3.11 [1.91-5.71] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v1: snapshot_hash (manifest-level) old=1e9801fe0f49111c/48a78eac4fe11345/560ebd new=1809fd4057fa5f2a/2638a21ccf202d35/2806ba (differs by construction: segment bytes differ)
- asof v10: check EQUAL, events_in_snapshot [10000]
- asof v10: snapshot_hash (manifest-level) old=0faadad7f1d31020/35f4931d3949a58a/3b729e new=31acc1b90eb43e4e/7f79389999cb964c/82bfaa (differs by construction: segment bytes differ)
- asof v5: check EQUAL, events_in_snapshot [5000]
- asof v5: snapshot_hash (manifest-level) old=069e8247eb9fd4a4/a49aab8d0caa9d82/a873bd new=13f6f9023abf2992/1d4c46b08ad251bd/439200 (differs by construction: segment bytes differ)
- tamper old: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 495, 'revisions:verify_detected': 5}
- tamper new: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 3, 'events:verify_detected': 463, 'revision_causes:verify_detected': 12, 'revisions:verify_detected': 22}
- re-ingest old: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.127; revisions replay new versions=[10]
- re-ingest new: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.145; revisions replay new versions=[10]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 227.6, new 123.9

### realistic text, N=100,000, 3 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 22,976,964 [22,976,964-22,976,964] | 12,632,285 [12,632,261-12,632,328] | 0.55 [0.55-0.55] |
| file count | files | 302.0 [302.0-302.0] | 302.0 [302.0-302.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 22,207,519 [22,207,519-22,207,519] | 11,766,524 [11,766,510-11,766,547] | 0.53 [0.53-0.53] |
| size: revisions dir | bytes | 423,670 [423,670-423,670] | 510,876 [510,863-510,929] | 1.21 [1.21-1.21] |
| size: MANIFEST | bytes | 64,765 [64,765-64,765] | 64,765 [64,765-64,765] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 16,401 [14,325-19,445] | 9,693 [9,405-13,224] | 0.66 [0.59-0.68] |
| open (verify all segments) | ms | 627.0 [600.1-1,101] | 1,582 [1,548-3,757] | 2.47 [1.44-6.26] |
| verify() | ms | 565.6 [416.1-800.3] | 1,801 [752.8-3,279] | 4.33 [0.94-5.80] |
| has_event per op | us | 0.049 [0.047-0.056] | 0.056 [0.045-0.057] | 1.00 [0.92-1.21] |
| id lookup, native scan per op | us | 1,613 [1,078-1,904] | 1,555 [1,123-3,215] | 0.82 [0.70-2.98] |
| id lookup, SQL registered per op | us | 327,117 [319,609-333,156] | 283,785 [232,065-345,728] | 0.89 [0.70-1.06] |
| register_into (snapshot->SQL) | ms | 197.9 [162.0-325.4] | 225.1 [148.4-397.5] | 1.14 [0.46-2.45] |
| range agg, SQL registered | ms | 234.0 [142.2-424.3] | 148.3 [101.6-260.6] | 0.71 [0.35-1.11] |
| range agg, native loop | ms | 7.990 [4.947-8.656] | 5.081 [4.541-6.025] | 0.70 [0.57-1.03] |
| full agg, SQL registered | ms | 139.8 [128.7-163.5] | 128.0 [122.8-187.4] | 0.92 [0.75-1.46] |
| single-event commit (b=1) | ms | 48.0 [25.7-57.2] | 29.2 [23.4-56.6] | 1.14 [0.41-1.18] |
| 1000-event commit | ms | 55.6 [33.4-205.3] | 42.3 [41.0-58.8] | 0.76 [0.29-1.23] |
| as-of v1: open_at | ms | 3.704 [2.993-4.512] | 22.5 [16.5-22.9] | 5.07 [4.46-7.52] |
| as-of v1: open_at+register+queries | ms | 7.199 [5.060-8.063] | 24.2 [18.5-25.1] | 3.49 [2.29-4.78] |
| as-of v100: open_at | ms | 502.9 [372.5-754.7] | 1,979 [1,091-2,490] | 2.62 [2.17-6.68] |
| as-of v100: open_at+register+queries | ms | 829.5 [668.7-1,206] | 2,428 [1,392-3,193] | 2.01 [1.68-4.78] |
| as-of v50: open_at | ms | 228.4 [208.5-530.2] | 903.4 [498.9-1,016] | 2.39 [1.92-3.96] |
| as-of v50: open_at+register+queries | ms | 406.4 [393.4-805.1] | 1,173 [643.6-1,223] | 1.58 [1.52-2.98] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v1: snapshot_hash (manifest-level) old=47ff8164a2ec67a6/868353bc29f320ac/c927c1 new=112be8ffbffc069a/32dc89eb23424599/9de573 (differs by construction: segment bytes differ)
- asof v100: check EQUAL, events_in_snapshot [100000]
- asof v100: snapshot_hash (manifest-level) old=1760690cbe94f723/1e12d59593a3bfda/47443b new=774ed15239e136d3/8e0ca1b90de13112/d42098 (differs by construction: segment bytes differ)
- asof v50: check EQUAL, events_in_snapshot [50000]
- asof v50: snapshot_hash (manifest-level) old=1e7c5854f537f597/54d830710e53a89a/e9cd5d new=05f24c3a64bd5c5c/dd2aaf850839ad68/e069ab (differs by construction: segment bytes differ)
- tamper old: trials=120, detected by verify=120, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 117, 'revisions:verify_detected': 3}
- tamper new: trials=120, detected by verify=120, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 109, 'revision_causes:verify_detected': 6, 'revisions:verify_detected': 5}
- re-ingest old: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=4.475; revisions replay new versions=[100]
- re-ingest new: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=3.427; revisions replay new versions=[100]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 229.8, new 126.3
