use forge_data::{DataDecomposer as D, Value};

fn text(t: &forge_data::DataTile, k: &str) -> Value {
    t.values[k].clone()
}

#[test]
fn identifiers_keep_their_digits() {
    let t = D::parse_csv("zip,id,x\n02139,12345678901234567,nan").unwrap();
    assert_eq!(text(&t[0], "zip"), Value::Text("02139".into()));
    assert_eq!(text(&t[0], "id"), Value::Text("12345678901234567".into()));
    assert_eq!(text(&t[0], "x"), Value::Text("nan".into()));
}

#[test]
fn nulls_do_not_stop_sorting() {
    let mut t = D::parse_csv("a,b\n3,x\n,x\n1,x").unwrap();
    let got: Vec<Value> = D::sort(&mut t, "a", false)
        .iter()
        .map(|t| text(t, "a"))
        .collect();
    assert_eq!(got, [Value::Null, Value::Number(1.0), Value::Number(3.0)]);
}

#[test]
fn a_quoted_newline_stays_in_its_record() {
    let t = D::parse_csv("a,b\n\"x\ny\",1").unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(text(&t[0], "a"), Value::Text("x\ny".into()));
}

#[test]
fn invalid_json_is_not_an_empty_list() {
    assert!(D::parse_json("[{").is_err());
}

#[test]
fn csv_round_trip_on_random_tables() {
    // Fixed seed. The values that came out must come back.
    let pool = [
        "",
        " ",
        "a",
        " a ",
        "02139",
        "1.50",
        "-3",
        "7",
        "true",
        "TRUE",
        "nan",
        "a,b",
        "q\"q",
        "l\nm",
        "r\rs",
        "12345678901234567",
        "\u{feff}z",
    ];
    let mut seed = 11u64;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 33) as usize % n
    };
    for _ in 0..400 {
        let cols = 1 + pick(3);
        let rows: Vec<Vec<Value>> = (0..1 + pick(4))
            .map(|_| {
                (0..cols)
                    .map(|_| match pool[pick(pool.len())] {
                        "" => Value::Null,
                        "7" => Value::Number(7.0),
                        "-3" => Value::Number(-3.0),
                        "true" => Value::Bool(true),
                        s => Value::Text(s.into()),
                    })
                    .collect()
            })
            .collect();
        let mut tiles = D::parse_csv("x\n1").unwrap();
        let template = tiles.remove(0);
        let tiles: Vec<_> = rows
            .iter()
            .map(|r| {
                let mut t = template.clone();
                t.values = r
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (format!("c{i}"), v.clone()))
                    .collect();
                t
            })
            .collect();
        let csv = D::reconstruct_csv(&tiles).unwrap();
        let back = D::parse_csv(&csv).unwrap();
        assert_eq!(back.len(), tiles.len(), "{csv:?}");
        for (a, b) in tiles.iter().zip(&back) {
            assert_eq!(a.values, b.values, "{csv:?}");
        }
    }
}
