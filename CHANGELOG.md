# Changelog

## [0.2.0]

### Fixed
- Zip codes, long ids, `nan` and decimals such as `1.50` are no longer turned into other values.
- Sorting works when a column holds nulls or mixed types.
- Quoted CSV fields may hold line breaks.
- Written CSV reads back to the same values; JSON writes whole numbers without `.0`.

### Changed
- `parse_csv`, `parse_json`, `parse_tsv`, `filter`, `aggregate`, `reconstruct_csv` and
  `reconstruct_json` return `Result`, so bad input is an error and not an empty or partial answer.
- Only lower-case `true` and `false` are booleans. Quoted CSV fields are always text.
