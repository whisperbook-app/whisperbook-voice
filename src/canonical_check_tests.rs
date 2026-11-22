//! Cut down from Voice 1.1.1's `canonical_refs_tests.rs` (ported from
//! whisperbook-conductor 1.4.1): the canonical check and the envelope, against the
//! decoding path (`serde_json::from_slice`, then `canonical`).
use super::*;
use crate::canonical;
use serde_json::json;

/// Whatever `envelope` accepts, the decoding path accepts as canonical, with the same
/// top-level `schema_id` and `schema_version`; what it leaves (`None`) the decoding path
/// decides.
fn agrees(bytes: &[u8]) {
    if let Some(found) = envelope(bytes) {
        let text = String::from_utf8_lossy(bytes);
        let value: Value = serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{e}: {text}"));
        assert_eq!(canonical(&value).unwrap(), bytes, "{text}");
        assert_eq!(found.schema_id, value["schema_id"], "{text}");
        assert_eq!(found.schema_version, value["schema_version"], "{text}");
    }
}
fn reference(n: u64) -> Value {
    json!({"schema_id":"whisperbook.segmentation","schema_version":1,"sha256":format!("{n:064x}"),"media_type":"application/json","byte_length":n})
}

#[test]
fn canonical_documents_are_accepted_with_their_envelope() {
    let documents = [
        json!({"schema_id":"whisperbook.reading_book","schema_version":1}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,"raw_book":reference(1),"blocks":[{"block_id":"b0","text":"One."},[],{},[reference(4),[reference(5)]]]}),
        json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"a":reference(1),"a b":reference(2),"a\u{0}":reference(3),"a\"":reference(4),"é":reference(5),"\u{1F600}":reference(6),"\u{FFFD}":reference(7)}),
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"nested":{"x":{"y":{"z":[reference(9),{"q":reference(8)}]}}}}),
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"numbers":[0,-1,7,123456789012345678u64,1234567890123456789u64,18446744073709551615u64,-9223372036854775808i64,0.5,-0.25,1e21,1.5e-7,123.456,1e300],"text":"line\nbreak\ttab \u{1} \u{7F} \\ / \" é 😀","literals":[true,false,null]}),
        // Nested envelopes are not the artifact's.
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"x":{"schema_id":"whisperbook.other","schema_version":2}}),
        json!({"schema_id":7,"schema_version":"1"}),
        json!({}),
    ];
    for document in documents {
        let bytes = canonical(&document).unwrap();
        assert!(
            envelope(&bytes).is_some(),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        agrees(&bytes);
    }
}

#[test]
fn bytes_that_are_not_canonical_or_not_json_are_left_to_the_decoding_path() {
    let whole =
        canonical(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"a":reference(1)}))
            .unwrap();
    let mut cases: Vec<Vec<u8>> = [
        &b" {}"[..],
        b"{} ",
        b"{ }",
        // Canonical, but not an artifact envelope: the decoding path decides.
        b"[]",
        b"\"text\"",
        b"{\"b\":1,\"a\":2}",
        b"{\"a\":1,\"a\":2}",
        b"{\"a\":01}",
        b"{\"a\":-0}",
        b"{\"a\":1.0}",
        b"{\"a\":1E5}",
        b"{\"a\":100000000000000000000000}",
        b"{\"a\":1e400}",
        b"{\"a\":\"\\u0041\"}",
        b"{\"a\":\"\\/\"}",
        b"{\"a\":\"\\u001F\"}",
        b"{\"a\":\"\\ud800\"}",
        b"{\"a\":\"\x01\"}",
        b"{\"a\":\"\xff\"}",
        b"{\"a\":tru}",
        b"{\"a\":[1,]}",
        b"{\"a\":[1 ]}",
        b"{\"a\"}",
        b"{\"a\":1",
        b"",
    ]
    .iter()
    .map(|case| case.to_vec())
    .collect();
    let mut deep = String::from("{\"a\":");
    deep.push_str(&"[".repeat(120));
    deep.push_str(&"]".repeat(120));
    deep.push('}');
    cases.push(deep.into_bytes());
    for cut in 0..whole.len() {
        cases.push(whole[..cut].to_vec());
    }
    for case in cases {
        assert!(
            envelope(&case).is_none(),
            "{}",
            String::from_utf8_lossy(&case)
        );
        agrees(&case);
    }
}

fn build(next: &mut dyn FnMut() -> u64, depth: u32) -> Value {
    let keys = [
        "a",
        "a b",
        "b",
        "sha256",
        "schema_id",
        "byte_length",
        "é",
        "\"q",
        "a\u{0}",
        "Z",
        "10",
        "1",
    ];
    match next() % if depth > 4 { 5 } else { 8 } {
        0 => json!(next() % 1000),
        1 => json!(-((next() % 1000) as i64)),
        2 => json!((next() % 10_000) as f64 / 64.0),
        3 => json!(["x", "y\n", "😀", "\\"][(next() % 4) as usize]),
        4 => [json!(true), json!(null), reference(next() % 50)][(next() % 3) as usize].clone(),
        5 => Value::Array((0..next() % 4).map(|_| build(next, depth + 1)).collect()),
        _ => Value::Object(
            (0..next() % 5)
                .map(|_| {
                    let key = keys[(next() % keys.len() as u64) as usize].to_owned();
                    (key, build(next, depth + 1))
                })
                .collect(),
        ),
    }
}

#[test]
fn envelope_matches_decoding_on_generated_and_mutated_documents() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..3000 {
        let mut document = serde_json::Map::new();
        document.insert("schema_id".into(), json!("whisperbook.mentions"));
        document.insert("schema_version".into(), json!(1));
        document.insert("body".into(), build(&mut next, 0));
        document.insert("more".into(), build(&mut next, 0));
        let bytes = canonical(&Value::Object(document)).unwrap();
        assert!(
            envelope(&bytes).is_some(),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        agrees(&bytes);
        let mut mutated = bytes.clone();
        let at = (next() % mutated.len() as u64) as usize;
        mutated[at] = b" \",:{}[]0-.eE\\a"[(next() % 15) as usize];
        agrees(&mutated);
    }
}

#[test]
fn names_is_the_decoding_paths_envelope_check() {
    let r = |id: &str, version: u32| ArtifactRef {
        schema_id: id.into(),
        schema_version: version,
        sha256: "0".repeat(64),
        media_type: "application/json".into(),
        byte_length: 0,
    };
    let found = |document: Value| envelope(&canonical(&document).unwrap()).unwrap();
    let mentions = found(json!({"schema_id":"whisperbook.mentions","schema_version":1}));
    assert!(mentions.names(&r("whisperbook.mentions", 1)));
    assert!(!mentions.names(&r("whisperbook.other", 1)));
    assert!(!mentions.names(&r("whisperbook.mentions", 2)));
    // The reading book is read in versions 1 and 2, each only under its own reference.
    let reading = found(json!({"schema_id":"whisperbook.reading_book","schema_version":2}));
    assert!(reading.names(&r("whisperbook.reading_book", 2)));
    assert!(!reading.names(&r("whisperbook.reading_book", 1)));
    for document in [
        json!({"schema_id":"whisperbook.mentions","schema_version":2}),
        json!({"schema_id":"whisperbook.mentions","schema_version":"1"}),
        json!({"schema_id":"whisperbook.mentions","schema_version":1.5}),
        json!({"schema_id":"whisperbook.mentions"}),
        json!({"schema_version":1}),
    ] {
        assert!(
            !found(document.clone()).names(&r("whisperbook.mentions", 1)),
            "{document}"
        );
    }
}
