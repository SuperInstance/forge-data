#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use uuid::Uuid;

/// One cell. Unquoted text becomes `Number` only if writing the number again
/// gives the same characters (`30` and `2.5` do; `02139`, `1.50`, `1e3`, `nan`
/// and long ids stay `Text`), and `Bool` only for `true` or `false`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Value {
    Text(String),
    Number(f64),
    Bool(bool),
    Null,
    Array(Vec<Value>),
    Object(HashMap<String, Value>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum DataKind {
    CsvRow,
    JsonNode,
    TomlEntry,
    YamlNode,
    TsvRow,
    Custom(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataTile {
    pub id: Uuid,
    pub kind: DataKind,
    pub values: HashMap<String, Value>,
    pub index: u64,
    pub schema_key: String,
    pub meta: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataStats {
    pub row_count: usize,
    pub field_count: usize,
    pub null_counts: HashMap<String, usize>,
    pub type_counts: HashMap<String, usize>,
}

/// Why input could not be read, written or computed without losing data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataError(pub String);

impl std::fmt::Display for DataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DataError {}

fn fail<T>(why: impl Into<String>) -> Result<T, DataError> {
    Err(DataError(why.into()))
}

/// Most columns a CSV or TSV header may have.
const MAX_COLUMNS: usize = 10_000;
/// Most cells (rows times columns) one table may hold.
const MAX_CELLS: usize = 10_000_000;

pub struct DataDecomposer;

impl DataDecomposer {
    /// Detect the data format from the first bytes of input.
    pub fn detect_format(input: &str) -> DataKind {
        let trimmed = input.trim_start();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            DataKind::JsonNode
        } else if trimmed.contains('\t') {
            // Heuristic: if tabs are present before any comma, likely TSV
            let first_line = trimmed.lines().next().unwrap_or("");
            if first_line.contains('\t') && !first_line.contains(',') {
                DataKind::TsvRow
            } else {
                DataKind::CsvRow
            }
        } else {
            DataKind::CsvRow
        }
    }

    /// Parse CSV into tiles. Quoted fields may hold commas, quotes and line
    /// breaks, and are always `Text`. Unquoted fields are trimmed; see
    /// [`Value`] for which become numbers. A short row is filled with `Null`;
    /// a long row, a repeated column name or a broken quote is an error.
    pub fn parse_csv(input: &str) -> Result<Vec<DataTile>, DataError> {
        table(csv_records(input)?, DataKind::CsvRow, ",")
    }

    /// Parse JSON into tiles. A top-level array gives one tile per element.
    /// Invalid JSON, a bare scalar, or an integer that `f64` cannot hold
    /// exactly is an error. Integers beyond 64 bits and long decimals are
    /// rounded to `f64`; of a repeated object key only the last is kept.
    pub fn parse_json(input: &str) -> Result<Vec<DataTile>, DataError> {
        let val: serde_json::Value =
            serde_json::from_str(input).map_err(|e| DataError(e.to_string()))?;
        match val {
            serde_json::Value::Array(arr) => arr
                .into_iter()
                .enumerate()
                .map(|(i, v)| json_to_tile(v, i as u64))
                .collect(),
            other => Ok(vec![json_to_tile(other, 0)?]),
        }
    }

    /// Parse TSV into tiles. There is no quoting; fields are trimmed. Errors
    /// are as for [`parse_csv`](Self::parse_csv).
    pub fn parse_tsv(input: &str) -> Result<Vec<DataTile>, DataError> {
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        let records = input
            .lines()
            .map(|l| {
                l.split('\t')
                    .map(|f| (f.trim().to_string(), false))
                    .collect()
            })
            .collect();
        table(records, DataKind::TsvRow, "\t")
    }

    /// Filter tiles by a field. Ops: "eq", "gt", "lt", "contains". Two values
    /// that both look like finite numbers compare as numbers for "gt" and
    /// "lt", and so does "eq" on a `Number`. An unknown op is an error.
    pub fn filter(
        tiles: &[DataTile],
        field: &str,
        op: &str,
        value: &str,
    ) -> Result<Vec<DataTile>, DataError> {
        let test: fn(&Value, &str) -> bool = match op {
            "eq" => value_eq,
            "gt" => |v, t| value_order(v, t) == Some(Ordering::Greater),
            "lt" => |v, t| value_order(v, t) == Some(Ordering::Less),
            "contains" => value_contains,
            _ => return fail(format!("unknown filter op: {op}")),
        };
        Ok(tiles
            .iter()
            .filter(|t| t.values.get(field).is_some_and(|v| test(v, value)))
            .cloned()
            .collect())
    }

    /// Sort tiles by a field. If `desc` is true, sort descending.
    pub fn sort(tiles: &mut [DataTile], field: &str, desc: bool) -> Vec<DataTile> {
        tiles.sort_by(|a, b| {
            let va = a.values.get(field);
            let vb = b.values.get(field);
            let ord = compare_values(va, vb);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        });
        tiles.to_vec()
    }

    /// Aggregate a numeric field. Ops: "sum", "mean", "min", "max", "count".
    /// Values that are not numbers or numeric text are skipped. The mean,
    /// minimum or maximum of no numbers, an overflowing result, a non-finite
    /// `Number` and an unknown op are errors.
    pub fn aggregate(tiles: &[DataTile], field: &str, op: &str) -> Result<f64, DataError> {
        let mut nums = Vec::new();
        for t in tiles {
            match t.values.get(field) {
                Some(Value::Number(n)) if !n.is_finite() => return fail("non-finite number"),
                Some(Value::Number(n)) => nums.push(*n),
                Some(Value::Text(s)) => nums.extend(number_key(s).map(|k| k.0)),
                _ => {}
            }
        }
        if nums.is_empty() && matches!(op, "mean" | "min" | "max") {
            return fail("no numbers to aggregate");
        }
        let out = match op {
            "sum" => nums.iter().fold(0.0, |a, b| a + b),
            "mean" => nums.iter().fold(0.0, |a, b| a + b) / nums.len() as f64,
            "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
            "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            "count" => nums.len() as f64,
            _ => return fail(format!("unknown aggregate op: {op}")),
        };
        if !out.is_finite() {
            return fail("result overflows");
        }
        Ok(out)
    }

    /// Write tiles as CSV, columns sorted by name. Text is quoted where needed
    /// to read back the same. Arrays and objects are written as JSON and read
    /// back as `Text`; a missing field reads back as `Null`.
    pub fn reconstruct_csv(tiles: &[DataTile]) -> Result<String, DataError> {
        if tiles.is_empty() {
            return Ok(String::new());
        }
        let fields = Self::schema(tiles);
        if fields.is_empty() {
            return fail("tiles have no fields to write");
        }
        let header: Vec<String> = fields
            .iter()
            .map(|f| {
                let plain = !f.is_empty() && !needs_quotes(f);
                if plain {
                    f.clone()
                } else {
                    quote(f)
                }
            })
            .collect();
        let mut lines = vec![header.join(",")];
        for tile in tiles {
            let mut row = Vec::with_capacity(fields.len());
            for f in &fields {
                row.push(match tile.values.get(f) {
                    Some(Value::Text(s)) => {
                        if needs_quotes(s) || parse_value(s) != Value::Text(s.clone()) {
                            quote(s)
                        } else {
                            s.clone()
                        }
                    }
                    Some(Value::Number(n)) if n.is_finite() => n.to_string(),
                    Some(Value::Number(_)) => return fail("non-finite number"),
                    Some(Value::Bool(b)) => b.to_string(),
                    Some(v @ (Value::Array(_) | Value::Object(_))) => {
                        let json = tile_value_to_json(v)?.to_string();
                        if needs_quotes(&json) {
                            quote(&json)
                        } else {
                            json
                        }
                    }
                    Some(Value::Null) | None => String::new(),
                });
            }
            lines.push(row.join(","));
        }
        // A final empty row needs its own line ending to be seen.
        if lines.last().is_some_and(String::is_empty) {
            lines.push(String::new());
        }
        Ok(lines.join("\n"))
    }

    /// Write tiles as a JSON array of objects. A non-finite number is an error.
    pub fn reconstruct_json(tiles: &[DataTile]) -> Result<String, DataError> {
        let mut arr = Vec::with_capacity(tiles.len());
        for tile in tiles {
            let mut map = serde_json::Map::new();
            for (k, v) in &tile.values {
                map.insert(k.clone(), tile_value_to_json(v)?);
            }
            arr.push(serde_json::Value::Object(map));
        }
        serde_json::to_string_pretty(&arr).map_err(|e| DataError(e.to_string()))
    }

    /// Extract all unique field names across tiles.
    pub fn schema(tiles: &[DataTile]) -> Vec<String> {
        let mut fields: Vec<String> = tiles
            .iter()
            .flat_map(|t| t.values.keys().cloned())
            .collect();
        fields.sort();
        fields.dedup();
        fields
    }

    /// Compute stats over a set of tiles.
    pub fn stats(tiles: &[DataTile]) -> DataStats {
        let fields = Self::schema(tiles);
        let mut null_counts = HashMap::new();
        let mut type_counts = HashMap::new();

        for field in &fields {
            let nulls = tiles
                .iter()
                .filter(|t| matches!(t.values.get(field), Some(Value::Null) | None))
                .count();
            null_counts.insert(field.clone(), nulls);
        }

        for tile in tiles {
            for v in tile.values.values() {
                let type_name = match v {
                    Value::Text(_) => "Text",
                    Value::Number(_) => "Number",
                    Value::Bool(_) => "Bool",
                    Value::Null => "Null",
                    Value::Array(_) => "Array",
                    Value::Object(_) => "Object",
                };
                *type_counts.entry(type_name.to_string()).or_insert(0) += 1;
            }
        }

        DataStats {
            row_count: tiles.len(),
            field_count: fields.len(),
            null_counts,
            type_counts,
        }
    }
}

// --- Helper functions ---

/// Fields of one record, each with whether it was quoted.
type Record = Vec<(String, bool)>;

fn csv_records(input: &str) -> Result<Vec<Record>, DataError> {
    let mut chars = input
        .strip_prefix('\u{feff}')
        .unwrap_or(input)
        .chars()
        .peekable();
    let (mut records, mut record) = (Vec::new(), Record::new());
    let (mut field, mut quoted, mut open) = (String::new(), false, false);
    while let Some(c) = chars.next() {
        if open {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => open = false,
                c => field.push(c),
            }
        } else if c == ',' || c == '\n' {
            if !quoted {
                field = field.trim().to_string();
            }
            record.push((std::mem::take(&mut field), quoted));
            quoted = false;
            if c == '\n' {
                records.push(std::mem::take(&mut record));
            }
        } else if quoted {
            if !c.is_whitespace() {
                return fail("text after a closing quote");
            }
        } else if c == '"' && field.trim().is_empty() {
            field.clear();
            (quoted, open) = (true, true);
        } else {
            field.push(c);
        }
    }
    if open {
        return fail("quoted field is not closed");
    }
    if !record.is_empty() || quoted || !field.is_empty() {
        if !quoted {
            field = field.trim().to_string();
        }
        record.push((field, quoted));
        records.push(record);
    }
    Ok(records)
}

fn is_blank(record: &Record) -> bool {
    matches!(record.as_slice(), [(f, false)] if f.is_empty())
}

fn table(records: Vec<Record>, kind: DataKind, sep: &str) -> Result<Vec<DataTile>, DataError> {
    let mut records = records.into_iter().skip_while(is_blank).peekable();
    let Some(header) = records.next() else {
        return Ok(Vec::new());
    };
    let headers: Vec<String> = header.into_iter().map(|(f, _)| f).collect();
    if headers.len() > MAX_COLUMNS {
        return fail("too many columns");
    }
    let mut seen = std::collections::HashSet::new();
    if let Some(twice) = headers.iter().find(|h| !seen.insert(h.as_str())) {
        return fail(format!("repeated column name: {twice}"));
    }
    let schema_key = headers.join(sep);
    let mut tiles = Vec::new();
    // With one column an empty line is a `Null` row; otherwise it is skipped.
    for record in records.filter(|r| headers.len() == 1 || !is_blank(r)) {
        if record.len() > headers.len() {
            return fail(format!("row {} has too many fields", tiles.len() + 1));
        }
        if (tiles.len() + 1).saturating_mul(headers.len()) > MAX_CELLS {
            return fail("too many cells");
        }
        let mut fields = record.into_iter();
        let values = headers
            .iter()
            .map(|h| {
                let value = match fields.next() {
                    Some((f, true)) => Value::Text(f),
                    Some((f, false)) => parse_value(&f),
                    None => Value::Null,
                };
                (h.clone(), value)
            })
            .collect();
        tiles.push(DataTile {
            id: Uuid::new_v4(),
            kind: kind.clone(),
            values,
            index: tiles.len() as u64,
            schema_key: schema_key.clone(),
            meta: HashMap::new(),
        });
    }
    Ok(tiles)
}

fn needs_quotes(s: &str) -> bool {
    s.contains([',', '"', '\n', '\r']) || s.trim() != s || s.starts_with('\u{feff}')
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A number only if writing it again gives the same characters, so that codes
/// such as `02139`, long ids, `nan` and `1.50` stay as text.
fn parse_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    match trimmed {
        "" => Value::Null,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match trimmed.parse::<f64>() {
            Ok(n) if n.is_finite() && n.to_string() == trimmed => Value::Number(n),
            _ => Value::Text(trimmed.to_string()),
        },
    }
}

/// Sort and comparison key of a finite number written as text. The integer part
/// separates integers too long for `f64`.
fn number_key(s: &str) -> Option<(f64, i128)> {
    if let Ok(i) = s.parse::<i128>() {
        return Some((i as f64, i));
    }
    let f = s.parse::<f64>().ok().filter(|f| f.is_finite())?;
    Some((f + 0.0, f as i128))
}

fn key_order(a: (f64, i128), b: (f64, i128)) -> Ordering {
    a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
}

fn value_key(v: &Value) -> Option<(f64, i128)> {
    match v {
        Value::Number(n) if !n.is_nan() => Some((n + 0.0, *n as i128)),
        Value::Text(s) => number_key(s),
        _ => None,
    }
}

fn json_to_tile(val: serde_json::Value, index: u64) -> Result<DataTile, DataError> {
    let values: HashMap<String, Value> = match val {
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| Ok((k, json_value_to_value(v)?)))
            .collect::<Result<_, DataError>>()?,
        arr @ serde_json::Value::Array(_) => {
            HashMap::from([("items".to_string(), json_value_to_value(arr)?)])
        }
        other => return fail(format!("expected an object or array, got {other}")),
    };
    let mut keys: Vec<&str> = values.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let schema_key = keys.join(",");
    Ok(DataTile {
        id: Uuid::new_v4(),
        kind: DataKind::JsonNode,
        values,
        index,
        schema_key,
        meta: HashMap::new(),
    })
}

fn json_value_to_value(v: serde_json::Value) -> Result<Value, DataError> {
    Ok(match v {
        serde_json::Value::String(s) => Value::Text(s),
        serde_json::Value::Number(n) => {
            let whole = n.as_i64().map(i128::from).or(n.as_u64().map(i128::from));
            match n.as_f64() {
                Some(f) if whole.is_none_or(|i| f as i128 == i) => Value::Number(f),
                _ => return fail(format!("number cannot be held exactly: {n}")),
            }
        }
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(json_value_to_value)
                .collect::<Result<_, _>>()?,
        ),
        serde_json::Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| Ok((k, json_value_to_value(v)?)))
                .collect::<Result<_, DataError>>()?,
        ),
    })
}

fn tile_value_to_json(v: &Value) -> Result<serde_json::Value, DataError> {
    Ok(match v {
        Value::Text(s) => serde_json::Value::String(s.clone()),
        Value::Number(n) if !n.is_finite() => return fail("non-finite number"),
        // Whole numbers that `f64` holds exactly are written without ".0".
        Value::Number(n)
            if n.fract() == 0.0 && n.abs() <= 9e15 && !(*n == 0.0 && n.is_sign_negative()) =>
        {
            serde_json::json!(*n as i64)
        }
        Value::Number(n) => serde_json::json!(*n),
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Null => serde_json::Value::Null,
        Value::Array(arr) => serde_json::Value::Array(
            arr.iter()
                .map(tile_value_to_json)
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| Ok((k.clone(), tile_value_to_json(v)?)))
                .collect::<Result<_, DataError>>()?,
        ),
    })
}

fn value_eq(v: &Value, target: &str) -> bool {
    match v {
        Value::Text(s) => s == target,
        Value::Number(_) => number_key(target)
            .zip(value_key(v))
            .is_some_and(|(t, n)| key_order(n, t) == Ordering::Equal),
        Value::Bool(b) => target.eq_ignore_ascii_case(&b.to_string()),
        Value::Null => target.is_empty() || target.eq_ignore_ascii_case("null"),
        _ => false,
    }
}

/// How a value stands to the target, if the two can be compared.
fn value_order(v: &Value, target: &str) -> Option<Ordering> {
    if let (Some(a), Some(b)) = (value_key(v), number_key(target)) {
        return Some(key_order(a, b));
    }
    match v {
        Value::Text(s) => Some(s.as_str().cmp(target)),
        _ => None,
    }
}

fn value_contains(v: &Value, target: &str) -> bool {
    match v {
        Value::Text(s) => s.contains(target),
        _ => false,
    }
}

/// A total order: missing, `Null`, booleans, numbers (and numeric text), other
/// text, arrays, objects.
fn compare_values(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    let rank = |v: Option<&Value>| match v {
        None => 0,
        Some(Value::Null) => 1,
        Some(Value::Bool(_)) => 2,
        Some(v) if value_key(v).is_some() => 3,
        Some(Value::Number(_)) => 4, // NaN
        Some(Value::Text(_)) => 5,
        Some(Value::Array(_)) => 6,
        Some(Value::Object(_)) => 7,
    };
    rank(a).cmp(&rank(b)).then_with(|| match (a, b) {
        (Some(Value::Bool(a)), Some(Value::Bool(b))) => a.cmp(b),
        (Some(a), Some(b)) => match (value_key(a), value_key(b), a, b) {
            (Some(x), Some(y), _, _) => key_order(x, y),
            (_, _, Value::Text(x), Value::Text(y)) => x.cmp(y),
            _ => Ordering::Equal,
        },
        _ => Ordering::Equal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_csv_basic() {
        let input = "name,age,city\nAlice,30,NYC\nBob,25,LA";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].kind, DataKind::CsvRow);
        assert!(matches!(tiles[0].values.get("name"), Some(Value::Text(s)) if s == "Alice"));
        assert!(matches!(tiles[0].values.get("age"), Some(Value::Number(n)) if *n == 30.0));
    }

    #[test]
    fn test_parse_csv_quoted() {
        let input = "name,desc\nAlice,\"Hello, World\"\nBob,\"He said \"\"hi\"\"\"";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        assert_eq!(tiles.len(), 2);
        assert!(matches!(tiles[0].values.get("desc"), Some(Value::Text(s)) if s == "Hello, World"));
        assert!(
            matches!(tiles[1].values.get("desc"), Some(Value::Text(s)) if s == "He said \"hi\"")
        );
    }

    #[test]
    fn test_parse_csv_empty() {
        let tiles = DataDecomposer::parse_csv("").unwrap();
        assert!(tiles.is_empty());
    }

    #[test]
    fn test_parse_json_array() {
        let input = r#"[{"name":"Alice","age":30},{"name":"Bob","age":25}]"#;
        let tiles = DataDecomposer::parse_json(input).unwrap();
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].kind, DataKind::JsonNode);
        assert!(matches!(tiles[0].values.get("name"), Some(Value::Text(s)) if s == "Alice"));
    }

    #[test]
    fn test_parse_json_single_object() {
        let input = r#"{"name":"Alice","age":30}"#;
        let tiles = DataDecomposer::parse_json(input).unwrap();
        assert_eq!(tiles.len(), 1);
        assert!(matches!(tiles[0].values.get("name"), Some(Value::Text(s)) if s == "Alice"));
    }

    #[test]
    fn test_parse_json_nested() {
        let input = r#"[{"name":"Alice","addr":{"city":"NYC"}}]"#;
        let tiles = DataDecomposer::parse_json(input).unwrap();
        assert_eq!(tiles.len(), 1);
        assert!(matches!(
            tiles[0].values.get("addr"),
            Some(Value::Object(_))
        ));
    }

    #[test]
    fn test_parse_tsv() {
        let input = "name\tage\tcity\nAlice\t30\tNYC\nBob\t25\tLA";
        let tiles = DataDecomposer::parse_tsv(input).unwrap();
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].kind, DataKind::TsvRow);
        assert!(matches!(tiles[0].values.get("name"), Some(Value::Text(s)) if s == "Alice"));
        assert!(matches!(tiles[0].values.get("age"), Some(Value::Number(n)) if *n == 30.0));
    }

    #[test]
    fn test_detect_csv() {
        assert_eq!(DataDecomposer::detect_format("a,b\n1,2"), DataKind::CsvRow);
    }

    #[test]
    fn test_detect_json() {
        assert_eq!(DataDecomposer::detect_format("[1,2]"), DataKind::JsonNode);
        assert_eq!(
            DataDecomposer::detect_format("{\"a\":1}"),
            DataKind::JsonNode
        );
    }

    #[test]
    fn test_detect_tsv() {
        assert_eq!(
            DataDecomposer::detect_format("a\tb\n1\t2"),
            DataKind::TsvRow
        );
    }

    #[test]
    fn test_filter_eq() {
        let input = "name,age\nAlice,30\nBob,25\nAlice,35";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let filtered = DataDecomposer::filter(&tiles, "name", "eq", "Alice").unwrap();
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn test_filter_gt() {
        let input = "name,age\nAlice,30\nBob,25\nCarol,35";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let filtered = DataDecomposer::filter(&tiles, "age", "gt", "28").unwrap();
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn test_filter_contains() {
        let input = "name,city\nAlice,New York\nBob,Los Angeles\nCarol,New Orleans";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let filtered = DataDecomposer::filter(&tiles, "city", "contains", "New").unwrap();
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn test_sort_asc() {
        let input = "name,age\nAlice,30\nBob,25\nCarol,35";
        let mut tiles = DataDecomposer::parse_csv(input).unwrap();
        let sorted = DataDecomposer::sort(&mut tiles, "age", false);
        assert!(matches!(sorted[0].values.get("name"), Some(Value::Text(s)) if s == "Bob"));
        assert!(matches!(sorted[2].values.get("name"), Some(Value::Text(s)) if s == "Carol"));
    }

    #[test]
    fn test_sort_desc() {
        let input = "name,age\nAlice,30\nBob,25\nCarol,35";
        let mut tiles = DataDecomposer::parse_csv(input).unwrap();
        let sorted = DataDecomposer::sort(&mut tiles, "age", true);
        assert!(matches!(sorted[0].values.get("name"), Some(Value::Text(s)) if s == "Carol"));
    }

    #[test]
    fn test_aggregate_sum() {
        let input = "name,score\nAlice,90\nBob,80\nCarol,70";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let sum = DataDecomposer::aggregate(&tiles, "score", "sum").unwrap();
        assert!((sum - 240.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_aggregate_mean() {
        let input = "name,score\nAlice,90\nBob,80\nCarol,70";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let mean = DataDecomposer::aggregate(&tiles, "score", "mean").unwrap();
        assert!((mean - 80.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_aggregate_count() {
        let input = "name,score\nAlice,90\nBob,80";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let count = DataDecomposer::aggregate(&tiles, "score", "count").unwrap();
        assert_eq!(count, 2.0);
    }

    #[test]
    fn test_reconstruct_csv() {
        let input = "name,age\nAlice,30\nBob,25";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let out = DataDecomposer::reconstruct_csv(&tiles).unwrap();
        // schema() sorts alphabetically, so header is "age,name"
        assert!(out.contains("age,name"));
        assert!(out.contains("30,Alice"));
        assert!(out.contains("25,Bob"));
    }

    #[test]
    fn test_reconstruct_json() {
        let input = r#"[{"name":"Alice","age":30}]"#;
        let tiles = DataDecomposer::parse_json(input).unwrap();
        let out = DataDecomposer::reconstruct_json(&tiles).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(parsed.is_array());
        assert_eq!(parsed[0]["name"], "Alice");
    }

    #[test]
    fn test_schema() {
        let input = "name,age,city\nAlice,30,NYC";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let schema = DataDecomposer::schema(&tiles);
        assert_eq!(schema, vec!["age", "city", "name"]);
    }

    #[test]
    fn test_stats() {
        let input = "name,age\nAlice,30\nBob,\nCarol,25";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let stats = DataDecomposer::stats(&tiles);
        assert_eq!(stats.row_count, 3);
        assert_eq!(stats.field_count, 2);
        assert_eq!(*stats.null_counts.get("age").unwrap_or(&0), 1);
    }

    #[test]
    fn test_parse_csv_whitespace_rows() {
        let input = "name,age\n\nAlice,30\n\nBob,25\n";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        assert_eq!(tiles.len(), 2);
    }

    #[test]
    fn test_filter_lt() {
        let input = "name,age\nAlice,30\nBob,25\nCarol,35";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let filtered = DataDecomposer::filter(&tiles, "age", "lt", "30").unwrap();
        assert_eq!(filtered.len(), 1);
        assert!(matches!(filtered[0].values.get("name"), Some(Value::Text(s)) if s == "Bob"));
    }

    #[test]
    fn test_aggregate_min_max() {
        let input = "name,val\nA,10\nB,50\nC,30";
        let tiles = DataDecomposer::parse_csv(input).unwrap();
        let min = DataDecomposer::aggregate(&tiles, "val", "min").unwrap();
        let max = DataDecomposer::aggregate(&tiles, "val", "max").unwrap();
        assert!((min - 10.0).abs() < f64::EPSILON);
        assert!((max - 50.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_json_bool_null() {
        let input = r#"[{"active":true,"note":null}]"#;
        let tiles = DataDecomposer::parse_json(input).unwrap();
        assert_eq!(tiles.len(), 1);
        assert!(matches!(
            tiles[0].values.get("active"),
            Some(Value::Bool(true))
        ));
        assert!(matches!(tiles[0].values.get("note"), Some(Value::Null)));
    }

    #[test]
    fn test_parse_value_bool_and_null() {
        assert!(matches!(parse_value("true"), Value::Bool(true)));
        assert!(matches!(parse_value("false"), Value::Bool(false)));
        assert!(matches!(parse_value("FALSE"), Value::Text(_)));
        assert!(matches!(parse_value(""), Value::Null));
        assert!(matches!(parse_value("42.5"), Value::Number(n) if (n - 42.5).abs() < f64::EPSILON));
    }
}
