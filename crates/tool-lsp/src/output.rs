use serde_json::{json, Value};

fn position(value: &Value) -> Option<(u64, u64)> {
    Some((
        value["line"].as_u64()?.checked_add(1)?,
        value["character"].as_u64()?.checked_add(1)?,
    ))
}

fn span(value: &Value) -> Option<Value> {
    let (line, character) = position(&value["start"])?;
    let (end_line, end_character) = position(&value["end"])?;
    Some(
        json!({"line":line,"character":character,"end_line":end_line,"end_character":end_character}),
    )
}

// Follow only known LSP structures: never rewrite positions in arbitrary data,
// documentation, diagnostic messages or extension-defined payloads.
pub(crate) fn compact(value: &mut Value) {
    if let Some(array) = value.as_array_mut() {
        for item in array {
            compact(item);
        }
        return;
    }
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in [
        "location",
        "children",
        "items",
        "from",
        "to",
        "relatedInformation",
    ] {
        if let Some(child) = object.get_mut(key) {
            compact(child);
        }
    }
    if let Some(ranges) = object.get_mut("fromRanges").and_then(Value::as_array_mut) {
        for range in ranges {
            if let Some(coordinates) = span(range) {
                *range = coordinates;
            }
        }
    }
    for key in ["uri", "targetUri"] {
        if let Some(path) = object
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| reqwest::Url::parse(s).ok())
            .and_then(|url| url.to_file_path().ok())
        {
            object.remove(key);
            object.insert("path".into(), json!(path.to_string_lossy()));
        }
    }
    for key in [
        "targetSelectionRange",
        "selectionRange",
        "targetRange",
        "range",
    ] {
        if let Some(Value::Object(coords)) = object.get(key).and_then(span) {
            object.extend(coords);
            for key in [
                "targetSelectionRange",
                "selectionRange",
                "targetRange",
                "range",
                "originSelectionRange",
            ] {
                object.remove(key);
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_links_nested_symbols_and_calls_are_one_based() {
        let range = json!({"start":{"line":0,"character":2},"end":{"line":1,"character":0}});
        let here = std::env::current_dir().unwrap().join("a b.rs");
        let uri = reqwest::Url::from_file_path(&here).unwrap().to_string();
        let mut result = json!([{ "targetUri":uri,"targetSelectionRange":range },
            {"children":[{"name":"a","location":{"uri":uri,"range":range}}]},
            {"from":{"name":"caller","range":range},"fromRanges":[range]},
            {"items":[{"message":"fixture","range":range,"data":{"range":range}}]}]);
        compact(&mut result);
        assert_eq!(
            result[0],
            json!({"path":here,"line":1,"character":3,"end_line":2,"end_character":1})
        );
        assert_eq!(result[1]["children"][0]["location"], result[0]);
        assert_eq!(result[2]["from"]["name"], "caller");
        assert_eq!(result[2]["fromRanges"][0]["line"], 1);
        assert_eq!(result[3]["items"][0]["data"]["range"], range);
    }
}
