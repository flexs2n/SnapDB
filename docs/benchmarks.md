# SnapDB Benchmarks

Run the reproducible lifecycle benchmark on your own machine and filesystem:

```bash
cargo bench -p snapdb-core --bench lifecycle_bench
```

## Reference Run

Measured on Windows 11 (NTFS, `cow=fallback_copy`, release profile) using [`crates/snapdb-core/benches/lifecycle_bench.rs`](../crates/snapdb-core/benches/lifecycle_bench.rs):

| Dataset | DB Size | Snapshot (Backup + `quick_check` + `BLAKE3`) | Branch | Diff (50 mutated rows, persistent `ReadSession`) | Rewind (Preserve + Swap) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **1k rows** | 0.24 MB | 15.7 ms | 9.6 ms | 9.0 ms | 20.2 ms |
| **10k rows** | 2.81 MB | 73.3 ms | 43.9 ms | 63.1 ms | 79.3 ms |
| **50k rows** | 14.00 MB | 282.2 ms | 27.0 ms | 271.0 ms | 350.2 ms |

On copy-on-write filesystems (macOS APFS `clonefile`, Linux Btrfs/XFS/ZFS `FICLONE`, or Windows ReFS Dev Drive `FSCTL_DUPLICATE_EXTENTS_TO_FILE`), **Branch** and **Rewind** file swaps complete in constant O(1) metadata time regardless of database size.
