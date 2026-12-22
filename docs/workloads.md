# Source recipes, parameter matrices and the Rust oracle

Phase 1D.1 of [Task 5](audit/12-phase-1-backlog.md) resolves source inputs offline. Inspection validates every selected combination and computes counts without generating rows. It needs no server, container, checkout, extension, network or output directory. All work described here is outside timed intervals.

## Inspect a selection

Build the Lab once with the cached dependencies. From the repository root, try these independent inspections.

```sh
export CARGO_NET_OFFLINE=true
cargo build --locked
lab=target/debug/etl-performance
"$lab" workload list
"$lab" workload inspect workloads/component/bytea.toml --json
"$lab" workload inspect matrices/bytea-size-null.toml --json
"$lab" workload inspect matrices/bytea-smoke.toml --plan plans/smoke.toml --json
"$lab" workload inspect matrices/bytea-size-null.toml --plan plans/preview.toml
"$lab" workload inspect --family application
"$lab" workload inspect --reference narrow@1 --reference ecommerce_orders@1
"$lab" workload inspect suites/smoke.toml --plan plans/smoke.toml
"$lab" workload inspect suites/coverage.toml --plan plans/smoke.toml
"$lab" workload inspect suites/historical.toml
"$lab" workload inspect --plan plans/smoke.toml
"$lab" workload inspect --width 32
"$lab" plan plans/smoke.toml --workload matrices/bytea-smoke.toml --json
"$lab" workload inspect matrices/bytea-size-null.toml --variant-id 54172029e07fca441e7c5fbab952545c8f17fdfa612760f94956c668a68b1c8a
```

With a full ID, inspection returns the selected ID alongside the fully validated selection. The ordinal starts at 1 and is informational. A missing ID is sufficient for individual use only when the selection has exactly one member. `Selection::single` rejects unknown IDs and missing choices. Duplicate identities invalidate the whole selection before any output.

### Add a table without recompiling

1. Save a UTF-8 TOML file anywhere. Start with [orders](../workloads/application/ecommerce_orders.toml) or [a single key](../workloads/reference/key-only.toml). Set `format_version = 1` and give `[dataset]` a name, positive integer version, family, default rows and optional nonnegative integer seed. Use a distinct name/version pair for a distinct definition.
2. Add `[[dataset.columns]]` in physical order. Supply `name`, `type`, `generator` and only the applicable options below. Exactly one column has `primary_key = true`. Put it anywhere. Names start with an ASCII letter, continue with ASCII letters, digits or underscores and fit 63 bytes. Names fold to lowercase. Duplicate and reserved system names fail. SQL types normalize case and whitespace. There are no expressions, includes, executable hooks or environment substitutions. Quoted choice strings are literal data.
3. Inspect the file directly. To make it discoverable, put it under [workloads](../workloads/) or use `workload list --catalog DIR` and `workload inspect --catalog DIR --family application`. The built-in catalog root uses the package directory recorded by Cargo. Supply an explicit root after relocating the catalog. Discovery reads standalone `.toml` files in sorted relative path order and rejects unreadable files, duplicate name/version pairs, symlinks, repeated inodes and cycles. There is no latest-version lookup. An explicit file bypasses discovery.
4. Optionally reference the recipe from a matrix or add it to a suite. References resolve against the declaring file. CLI path arguments use the caller's directory. Keep matrices and suites outside catalog roots. A running process holds an immutable snapshot. The next inspection reads edits. The [extension tests](../tests/workloads/cli.rs) add support tickets after compilation, rename and reorder fields, and move the directory across processes.

## Resolution and counting

Use [example A](../matrices/bytea-size-null.toml) for a Cartesian product or [example B](../matrices/bytea-smoke.toml) for fixed parameters plus an axis. Both use the same [BYTEA recipe](../workloads/component/bytea.toml). A simple file contributes one variant. A suite contains `format_version = 1` and `[suite]` with a nonempty `files` list of recipes or matrices. Nested suites and duplicate entries fail. Suite counts add in declaration order. Family selection reads recipes only. No command expands the catalog into a campaign.

| Input | Effective variants |
|---|---|
| `matrices/bytea-size-null.toml` | 3 row counts × 4 NULL rates × 4 sizes = 48. The standalone defaults occur at ordinal 23. |
| `matrices/bytea-smoke.toml` | 2 rates with fixed 256 bytes. N is 100,000 alone or 1,000 with smoke. |
| `matrices/orders.toml` | 3 JSON depths × 3 notes NULL rates = 9. The zero rate changes the inferred notes schema. |
| `matrices/text-fixed.toml` | Repeated and dispersed text at 256 bytes. Compare with the standalone 0–512 byte range. |
| `matrices/narrow-volume.toml` | The same narrow row at 100,000 and 1,000,000 rows. |
| `matrices/bytea-1312.toml`, `matrices/arrays-1329.toml` | 2 rates at 64 bytes and 3 INT4 array widths. |
| `suites/smoke.toml` | 5 in order — narrow, both small BYTEA cases, orders, INT4 array of length 8. |
| `suites/coverage.toml` | 28 including every type and generator, both compression cases and both historical grids. |
| `suites/historical.toml` | 5 historical inputs only. |

A matrix has a `[workload]` table with a single `file`. Use `[overrides]` or `[matrix]` for rows, and `[overrides.columns.NAME]` or `[matrix.columns.NAME]` for generation parameters. Fixed properties take one value. Axes take nonempty lists, including lists of lists for `weights` and `values`. For example, `weights = [[1,1,1,1],[10,40,45,5]]` is one axis. Each property can appear in at most one role. Structure, key, generator, seed and explicit nullable constraints stay fixed. Preserve the recipe's fixed or ranged length syntax when overriding it.

- Rows use the first available value in `matrix.rows`, `overrides.rows`, plan rows and `dataset.rows`. Smoke requires 1,000 and reference requires 100,000 for every combination. A v1 exploratory plan still requires a default above 100,000. Offline exploration can cross smaller and larger N. Real preparation must recheck scale and resource limits for the chosen variant.
- Column parameters use axis, fixed override, declared value, then generator default. Recompute nullability and validate all interactions after merging. Any invalid combination rejects the selection with its coordinates. No rows or derived TOML files are written.
- Rows are outermost. Remaining axes sort by normalized `columns.name.parameter` path. Lists retain their order. The last axis advances fastest. Every group records normalized axes, fixed values, original recipe parameters and fully defaulted base columns. Each variant points to its one-based group and gives coordinates, rows and source, seed, sort key, effective columns and bounds. `schema_changed` compares with the base schema.
- The [v1 plan](audit/10-proposed-architecture.md) remains independently serializable. `plan PLAN --workload FILE` adds a sibling workload report. An explicit selection supersedes widths for source resolution. Combining a file with explicit `--width`, or CLI `--rows` with matrix or override rows, fails. Without a new selection, plan widths apply. The sole legacy adapter pins two ordinary recipe documents for compatibility with [08](audit/08-benchmark-methodology.md). Width 0 yields BIGINT key i and INT4 payload i. Widths 8, 32 and 128 yield ordered INT4 arrays [i, …, i+W−1], lower bound 1. Both columns are required and seed is null. Smoke defaults to 8. The 32-column payload is selected by its file or `wide@1`.

### Actual preview excerpt

These coordinates come from `workload inspect matrices/bytea-size-null.toml --plan plans/preview.toml --json`. N comes from `matrix.rows`. Both payload parameters come from `matrix.columns.payload`. Seed 42 and explicit `nullable = true` come from `bytea@1`. Every N occurs 16 times. Each size and each rate occurs 12 times.

| Ordinal | N | NULL probability | Bytes | Full variant ID |
|---:|---:|---:|---:|---|
| 1 | 10000 | 0.0 | 64 | `54172029e07fca441e7c5fbab952545c8f17fdfa612760f94956c668a68b1c8a` |
| 5 | 10000 | 0.1 | 64 | `2545ed67b3fe0fc13f42642adcae61b40400224888b2fd7dce74d21408390fe0` |
| 48 | 1000000 | 0.9 | 4096 | `c6812d16e94c19add5e3d3c0f9f85adb01b56fd60069acf9d26461402c004436` |

The [projection plan](../plans/preview.toml) supplies two unresolved revision roles, two destinations, ten pairs per variant and destination, and two warmups per variant, revision and destination. This gives 48 × 2 × 10 = **960 pairs**, 960 × 2 = **1,920 measured trials**, 48 × 2 × 2 × 2 = **384 warmups** and **2,304 projected executions**. Backend counts never enter this product. There is no scheduler or observation. Without a plan the trial factors are unknown. A single-revision v1 plan specifies warmups but has no unpaired repetition count. The JSON summary uses null and an explicit reason for unavailable estimates.

## Catalog and historical limits

| Family under `workloads/` | Standalone recipes by file stem |
|---|---|
| `reference` | `key-only`, `narrow`, `wide` (key plus 32 INT4), `heavy` (8 KiB cyclic text) |
| `component` | `integers`, `floats`, `decimals`, `text`, `bytea`, `documents`, `temporal`, `uuid`, `arrays` |
| `application` | `ecommerce_orders`, `events`, `saas`, `messages`, `payments`, `iot`, `analytics` |
| `historical` | `int4-array` and the separate `text-array` comparison proposed in [04](audit/04-destinations.md) |

Use the historical **suite** for #1312 and #1329 together. #1312 reuses the component recipe with 64-byte present payloads and 90% or 10% NULL probability, hence 10% or 90% presence. Its IDs match the corresponding coordinates of A at equal N. #1329 reuses the original array rules. These are input reconstructions only. They establish no performance effect or upstream execution compatibility.

Three other scenarios need evidence beyond a source table. #1306 requires replication metadata and a replication lifecycle. #1309 requires setup and loading of many schemas and their catalog state. #1310 requires change data capture, an ordered stream of mutations and a BigQuery destination. None is an executable recipe or a passed check here.

## Generator contract v2

The public [workloads module](../src/workloads/mod.rs) keeps the existing `plan::Workload`, `plan::Dataset` and `config::Resolved` meanings intact. The CLI uses `local::resolve_file` to parse a plan offline. `catalog::Document` validates a `recipe::DatasetDoc` into a `Recipe`. `Catalog` and `Source` select documents. `matrix::Grid` checks the product. `Selection::resolve` returns ordered `Group` and `Variant` snapshots plus a `Projection`. `Variant::origin()` retains the group, declared recipe and file provenance. Use `Variant::columns()` and `sort_key()` for the effective table. The [oracle](../src/workloads/oracle.rs) returns typed `Cell` values via `row(i)` or `iter_rows()`. It never opens a file, reads an observed key, sorts keys, serializes transport data or retains previous rows.

`row(i)` returns `Result<Vec<Cell>, OracleError>`. Invalid positions produce `PositionOutOfRange`. Each item of `iter_rows()` is a row result. Propagate errors immediately in future preparation and certification. Only completion of positions 1 through N is normal EOF. A failed draw invalidates the entire row and must fail the operation.

### Columns and options

Every column accepts optional `primary_key` (default false), `nullable` and `null_ratio` (default zero). Explicit true keeps the schema nullable even at zero. Without a declaration the column is nullable exactly when its resolved rate is positive. Keys must be required. Required columns reject positive rates. A BIGINT key requires a positive sequence step. UUID keys require `deterministic_uuid`. All ranges below include both endpoints. Unknown keys, inapplicable options, missing required values and incompatible type/generator pairs fail.

| Type | Generator and parameters | Value at logical position i, starting at 1 |
|---|---|---|
| INT2, INT4, BIGINT | `sequence` with integer `start`, nonzero `step` | start + (i−1) × step. Validate both endpoints with signed 128-bit intermediates. |
| INT2, INT4, BIGINT | `constant` with `value`, or `uniform` with `min`, `max` | Signed 16, 32 or 64 bits. Use the bounded draw below for uniform. |
| REAL, DOUBLE PRECISION | `constant` or `uniform` as above, in integer ticks | Divide ticks by 256. Tick magnitudes up to 2²⁴ or 2⁵³ respectively ensure finite exact dyadic values. Preserve IEEE bits. |
| NUMERIC(p,s) | `constant` or `uniform` with quoted decimal strings | 1 ≤ p ≤ 18, 0 ≤ s ≤ p. Optional minus, decimal digits, optional dot and 1…s fractional digits. Right-pad to s places. Magnitude in units ≤ 10ᵖ−1. Use integer arithmetic throughout. |
| TEXT, BYTEA | `variable_text`, `binary` respectively. Use `size_bytes` or both `min_bytes`, `max_bytes`. Optional `content` defaults to `dispersed`. | Choose length with stream 2. `repeated` repeats byte 0x78. `cyclic` repeats lowercase ASCII a–z. Dispersed content uses stream 3 below. Zero length is valid. |
| TEXT | `choice` with `values` and optional `weights` | 1…16 distinct UTF-8 literals, each ≤64 bytes without NUL. Weights are positive u32, one per value, default all ones. Reduce stream 1 modulo the sum and select the first cumulative weight strictly above the result. |
| UUID | `deterministic_uuid` | First eight bytes of block (4,0) at position 0 followed by i as unsigned big-endian u64. Unique and increasing in byte order. No version-bit rewrite. |
| UUID | `foreign_reference` with `cardinality` C and optional `distribution` | Same column-specific prefix construction. Default `uniform` uses suffix 1…C. `hotspot` requires C ≥ 2. Set H = ceil(C/5). Stream 5 below threshold 800000 picks 1…H, otherwise H+1…C. Reduce stream 1 inside the chosen range. C bounds the domain, observed distinct counts can be smaller. No second table or FK. |
| DATE | `time_sequence` with quoted `start` YYYY-MM-DD and nonzero `step_days` | Gregorian calendar years 0001…9999, signed days from 1970-01-01. Use the sequence formula. |
| TIMESTAMP, TIMESTAMPTZ | `time_sequence` with quoted `start` and nonzero `step_us` | YYYY-MM-DDTHH:MM:SS with optional 1…6 fractional digits. Append mandatory Z only for TIMESTAMPTZ. No leap seconds. Exact microseconds from the Unix epoch, naive for TIMESTAMP and UTC for TIMESTAMPTZ. Both endpoints must stay within the calendar domain. |
| JSON, JSONB | `nested_json` with `depth` 1…16 and `size_bytes` | Start with `{"v":[null,true,1,"x"],"pad":""}`. Wrap in `{"o":…}` depth−1 times. Minimum length 32 + 6 × (depth−1). Fill pad with lowercase ASCII letter a + ((i−1) mod 26) to the exact target. No whitespace. JSON null remains a JSON scalar. SQL NULL masks the entire cell separately. |
| INT4[], TEXT[] | `array` with `length` or both `min_length`, `max_length`, optional `element_null_ratio` default zero | One dimension, lower bound 1 for nonempty lists. Length by stream 2, empty list at zero. At zero-based offset j use i+j as INT4 or ASCII v followed by its decimal digits. Mask elements independently with stream 6, index j. Validate INT4 headroom and reject a positive element rate on an always-empty list. |

### Indexed bytes for independent SQL generation

The exact block is SHA-256 of the concatenation below. `00` is one zero byte. The seed is a nonnegative TOML integer. An omitted seed is recorded as null and supplies zero if a stream is used. Legacy shapes consume no random bytes.

```text
ASCII("etl-data-v1") || 00 || u64be(seed) || ASCII(normalized_column_name)
|| 00 || u8(stream) || u32be(i) || u32be(index)
```

The block encoding stays at `etl-data-v1` across generator versions 1 and 2. All integer fields have fixed widths. Use index 0 unless specified. Interpret the first eight digest bytes as an **unsigned** big-endian integer W in [0, 2⁶⁴−1].

| Stream | Purpose |
|---:|---|
| 0 | Whole-cell SQL NULL mask |
| 1 | Numeric draw with retries, choice or reference suffix |
| 2 | Byte or element count |
| 3 | Content blocks at indices 0, 1, … |
| 4 | UUID prefix at i = 0 |
| 5 | Hotspot group |
| 6 | Element NULL mask at index j |

For dispersed bytes concatenate full content blocks and take exactly the requested prefix. BYTEA keeps every byte. TEXT maps each byte modulo 64 to the zero-based character of `ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/`. This is a per-byte mapping without padding.

Rates are TOML numbers in [0,1] representable in millionths. Round the parsed value times 1,000,000 to the nearest integer and require division by 1,000,000 to recover the parsed value exactly. Use W mod 1,000,000 < ppm. Zero never masks and one always masks. Intermediate probabilities give no quota guarantee. The mask never advances any other stream. Changing N preserves existing row prefixes. Adding a different column cannot perturb an existing draw.

### Numeric uniform draws and the PostgreSQL handoff

Generator v2 changes only numeric `Rule::Uniform`. Apply the following algorithm independently in PostgreSQL in 1D.2. Use exact integer arithmetic throughout the draw. PostgreSQL intermediates must accommodate 2⁶⁴, for example with exact `numeric` values.

1. Use the validated inclusive bounds L and U in signed integer units, scaled decimal coefficients or dyadic ticks. Compute S = U − L + 1 in wide signed arithmetic. Then 1 ≤ S ≤ M, where M = 2⁶⁴ = 18446744073709551616. Set T = M − (M mod S). Both S and T can equal M.
2. For each present cell start at stream 1, block index 0. If W < T, accept immediately and return L + (W mod S). For the full BIGINT domain T = S = M and every word is accepted.
3. If W ≥ T, increment only the unsigned 32-bit block index and hash a fresh block with the same prefix, seed, column name, stream and row. Index 4294967295 is usable once. Rejection there raises `UniformExhausted` with row and column. Abort without wrapping, substituting a value, skipping a row or reporting EOF.
4. Convert the accepted integer to the declared type. Keep NUMERIC units at scale s, and divide REAL and DOUBLE PRECISION ticks by 256 exactly. A first-word acceptance retains the v1 value.

The accepted interval [0,T) consists of whole sets of S residues. Each residue has exactly T/S preimages. Given independent uniform words, the first accepted result is uniform conditional on success. A fixed seed yields deterministic rows without guaranteed frequencies.

The rejection guarantee applies only to numeric draws. Lengths and UUID reference suffixes (including distribution `uniform`) still use A + (W mod (B − A + 1)) for the selected range [A,B], at index 0 of streams 2 and 1 respectively. NULL masks, weighted choices, hotspot selection and content also keep their original reductions. Modulo bias can remain in these other draws.

### Independent reference vectors

Python `hashlib` and `struct.pack` give the following stream 1 vectors at seed 42. For `large`, copy [integers](../workloads/component/integers.toml) and change only the maximum to 4611686018427387903. For `balance`, use [decimals](../workloads/component/decimals.toml) unchanged.

| Column and row | T | Rejected W at index 0 | Accepted W at index 1 | v1 units | v2 units |
|---|---:|---:|---:|---:|---:|
| large, 2 | 13835058055282163712 | 14424974795957159984 | 2506044468591615493 | −8633455296179779536 | −6717327568263160315 |
| balance, 38 | 17999999999999999991 | 18094722473458139531 | 4729814384173642498 | −905277526541860459 | −270185615826357499 |

Over positions 1…100000, the three consecutive BIGINT intervals of width 2⁶² starting at −2⁶³ contain [49788, 25074, 25138] values in v1 and [33140, 33367, 33493] in v2. For `balance`, S = 1999999999999999999. The count with coefficient − L < 446744073709551625 changes from 24075 to 22218. These counts are deterministic regression checks. The [exhaustive test](../src/workloads/oracle.rs) checks the production reduction for every word and span in an eight-bit domain.

The [oracle tests](../tests/workloads/oracle.rs) pin values computed separately with Python hashlib, integer arithmetic and struct.pack. Seed 42 and N = 100,000 apply below. Hex values are in big-endian order. For the unmasked payload bytes use the zero-rate coordinates of A.

| Recipe and field | i = 1 | i = 7 | i = N |
|---|---|---|---|
| integers · small | 25541 | 17757 | 29306 |
| integers · fixed | −2147483648 | −2147483648 | −2147483648 |
| integers · large | −5610395028915200088 | −3100059534933445715 | −2770233496316644680 |
| floats · single bits | `c652ac34` | `c59b5fd0` | `c776ece4` |
| floats · double_value bits | `c2afec1369aa4184` | `427180c7798f9a80` | `42bf4be8d2688442` |
| decimals · balance units, scale 6 | −839973552145359646 | −714276868280981533 | −68188331166970451 |
| orders · id suffix, prefix `6b7123814b574b71` | 1 | 7 | 100000 |
| orders · customer_id suffix, prefix `a18fd63215bb97ee` | 9447 | 3911 | 9739 |
| saas · tenant suffix, prefix `3ce28cdc9f55a171` | 64 | 16 | 5 |
| orders · status, currency, amount units | shipped, USD, 458786 | shipped, EUR, 731351 | shipped, EUR, 425983 |
| orders · notes length | 1941 | SQL NULL | 1656 |
| temporal · calendar days | 11016 | 11022 | 111015 |
| temporal · wall microseconds | 1704067200123456 | 1704067200123450 | 1704067200023457 |
| orders · created_at microseconds | 1704067200000000 | 1704067206000000 | 1704167199000000 |
| payload mask residue | 439085 | 953889 | 41420 |
| BYTEA first eight bytes | `d05b10d0e60cc93e` | `4761bc5c602875c4` | `6860636fa29261f0` |
| text · length and prefix | 260, `QbQQmMJ+` | 99, `Hh8cgo1E` | 202, `ogjviShw` |
| documents · 512-byte JSON and JSONB pad | 468 × a | 468 × g | 468 × d |
| arrays · numbers | [1,2,3,4,5,NULL] | [7,8,9] | [100000] |
| arrays · labels | [NULL,v2,v3,v4] | [v7,v8,NULL] | [] |

## Identities, budgets and handoff

The raw file SHA-256 covers the exact UTF-8 bytes of each input document. Preserve it for provenance. For each normalized hash use lowercase SHA-256 over compact serde_json UTF-8 of `["etl-performance",domain,1,value]`. Tuple positions and struct declaration order are part of canonical version 1. Ordered columns are never sorted. Maps use lexicographic keys. Normalized rates in coordinates serialize as numeric probabilities. Effective columns store integer ppm.

| Domain | Canonical value |
|---|---|
| `recipe` | [generator version, name, recipe version, declared N, seed, base columns, ordered tri-state nullable declarations] |
| `matrix` | [recipe hash, sorted fixed property map, ordered array of {path, values}] |
| `input` | [generator version, effective columns, effective N, seed] |
| `variant` | [name, recipe version, complete input tuple] |

Column order within each object is name, type, primary_key, nullable, null_ppm, rule. Types serialize as uppercase names except NUMERIC, which holds precision then scale. Rule fields begin with the generator tag and follow [Rule declaration order](../src/workloads/recipe.rs). Decimal and temporal parameters use scaled integers and epoch units. Fixed lengths normalize to equal bounds. Family is editorial. File paths, comments, TOML property order, hidden defaults, coordinate order, ordinal, backend, destination, repetition, build and runtime details stay outside variant identity. The separate [plan hash](audit/10-proposed-architecture.md) retains its original v1 contract. Record both plan hash and variant ID when associating a source with a plan.

Bump `format_version` for incompatible syntax, `dataset.version` for a changed published recipe, and `GENERATOR_VERSION` whenever an algorithm or default can change generated values. Update independent vectors with the algorithm. Changing canonical bytes requires a new hash format version. Editorial changes require no value-version bump.

Phase 1D.1.1 raises the global `GENERATOR_VERSION` from 1 to 2. Recipe and input hashes include that version directly. Matrix hashes include the recipe hash, and variant IDs include the input tuple. Reinspect every selection to obtain v2 IDs, even for BYTEA and historical arrays whose values stay unchanged. Document syntax, recipe versions, canonical encoding, raw file hashes and v1 plan hashes remain unchanged for the same inputs.

| Limit | Inclusive bound |
|---|---|
| Recipe, matrix or suite file | 64 KiB, 2 MiB aggregate per read operation. V1 plan input retains its own 1 MiB limit. |
| Catalog | 128 recipes, 1,024 visited entries including root, depth 16 |
| Suite or explicit reference list | 64 entries |
| Matrix | 12 axes and 12 fixed properties, 64 values per axis |
| Selection | 512 variants and 8 MiB compact selection JSON. Oversized selections fail without truncation. |
| Table | 64 columns, 1…2,147,483,647 rows, reference cardinality within the same range |
| Cell | 1 MiB generated text, binary or JSON, 4,096 array elements, choice and JSON limits above |
| Row and dataset | 4 MiB and 4 TiB of bounded logical payload per variant |

The conservative logical bound charges one presence byte per cell plus 8 for scalar numbers or time values, 16 for UUID, the maximum literal or generated byte length for strings, bytes and JSON, or a four-byte array length plus 5 per INT4 element or 16 per TEXT element. The summary sums variant bounds once each. These estimates do not predict heap allocation, transport size, TOAST, index or disk bytes. All grid products, suite sums and trial projections are checked before expanding the product. Validation builds bounded descriptors only. No configuration creates derived recipe files.

In 1D.2 the SQL compiler and source preparation will consume exactly one validated variant, recheck resources, render SQL, load, publish and record the rendered SQL hash and physical footprint. In 1D.3 an ordered source read and the independent Rust oracle will establish observed values and a logical digest for that variant. Neither proof exists at this stage. No PostgreSQL qualification or performance inference follows from an offline preview.

```sh
export CARGO_NET_OFFLINE=true
cargo test --locked --lib workloads::
cargo test --locked --test workloads matrices::
cargo test --locked --test workloads validation::
cargo test --locked --test workloads oracle::
cargo test --locked --test workloads cli::
cargo test --locked --test plans
```
