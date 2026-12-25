//! Leaves out of a result what the client already has: parts it received for
//! an earlier turn, output that was streamed while the command ran, and a diff
//! that the same result holds twice. Used only when the client asks for it.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) type Reply = std::result::Result<Value, String>;
/// Digests of the fields of a value, or of the whole value under "".
pub(super) type Known = BTreeMap<String, String>;

const UNCHANGED: &str = "$unchanged";
const STREAMS: [&str; 2] = ["stdout", "stderr"];

fn digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string()))
}

pub(super) fn known(saved: &Value) -> Known {
    match saved {
        Value::Object(fields) => {
            fields.iter().map(|(name, value)| (name.clone(), digest(value))).collect()
        }
        value => [(String::new(), digest(value))].into(),
    }
}

/// On the host: removes what `known` lists.
pub(super) fn omit_known(value: Value, known: &Known) -> Value {
    match value {
        Value::Object(mut fields) => {
            let same: Vec<String> = fields
                .iter()
                .filter(|(name, value)| known.get(*name).is_some_and(|old| *old == digest(value)))
                .map(|(name, _)| name.clone())
                .collect();
            if !same.is_empty() {
                fields.retain(|name, _| !same.contains(name));
                fields.insert(UNCHANGED.into(), json!(same));
            }
            Value::Object(fields)
        }
        value if known.get("").is_some_and(|old| *old == digest(&value)) => {
            json!({ UNCHANGED: [""] })
        }
        value => value,
    }
}

/// On this computer: puts back what the host left out. A host with an older
/// build sends everything.
pub(super) fn restore_known(mut value: Value, saved: Option<Value>) -> Result<Value> {
    let Some(same) = value.as_object_mut().and_then(|fields| fields.remove(UNCHANGED)) else {
        return Ok(value);
    };
    let mut saved = saved.context("The host left out data that is not saved here")?;
    for name in same.as_array().into_iter().flatten().filter_map(Value::as_str) {
        if name.is_empty() {
            return Ok(saved);
        }
        value[name] = saved.get_mut(name).context("Unknown field")?.take();
    }
    Ok(value)
}

/// What was sent of one output stream.
#[derive(Default, Clone)]
pub(super) struct Streamed {
    hash: Sha256,
    length: u64,
}

impl Streamed {
    /// A chunk can repeat bytes after a reconnect.
    pub(super) fn add(&mut self, at: u64, data: &[u8]) {
        let known = self.length.saturating_sub(at) as usize;
        if at <= self.length && known < data.len() {
            self.hash.update(&data[known..]);
            self.length += (data.len() - known) as u64;
        }
    }

    fn holds(&self, text: &str) -> bool {
        self.length == text.len() as u64 && self.hash.clone().finalize() == Sha256::digest(text)
    }
}

/// What `pack` left out.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Omitted {
    /// `(stream, bytes)`: the text is the streamed output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    streams: Vec<(usize, u64)>,
    /// `file_change` equals the one of the only change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    diff: bool,
}

impl Omitted {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A failed call reports its result as JSON text.
fn edit<T>(reply: &mut Reply, pretty: bool, change: impl FnOnce(&mut Value) -> T) -> Option<T> {
    match reply {
        Ok(value) => value.is_object().then(|| change(value)),
        Err(text) => {
            let mut value: Value = serde_json::from_str(text).ok().filter(Value::is_object)?;
            let done = change(&mut value);
            *text = if pretty { format!("{value:#}") } else { value.to_string() };
            Some(done)
        }
    }
}

/// On the host. `sent` is how much of each stream the client has or will have
/// before this result.
pub(super) fn pack(reply: &mut Reply, streamed: &[Streamed; 2], sent: [u64; 2]) -> Omitted {
    edit(reply, false, |value| {
        let mut omitted = Omitted::default();
        for (stream, key) in STREAMS.into_iter().enumerate() {
            let text = value[key].as_str().unwrap_or_default();
            let length = text.len() as u64;
            if length > 0 && sent[stream] == length && streamed[stream].holds(text) {
                omitted.streams.push((stream, length));
                value[key] = json!("");
            }
        }
        if value["file_change"].is_object()
            && value["file_change"] == value["changes"][0]["file_change"]
        {
            value["file_change"] = Value::Null;
            omitted.diff = true;
        }
        omitted
    })
    .unwrap_or_default()
}

/// On this computer. `read` returns a stream's log.
pub(super) fn unpack(
    reply: &mut Reply,
    omitted: &Omitted,
    mut read: impl FnMut(usize) -> Result<String>,
) -> Result<()> {
    if omitted.is_empty() {
        return Ok(());
    }
    edit(reply, true, |value| {
        for (stream, length) in &omitted.streams {
            let key = STREAMS.get(*stream).context("Unknown stream")?;
            let text = read(*stream)?;
            ensure!(text.len() as u64 == *length, "The output of the command is incomplete");
            value[*key] = json!(text);
        }
        if omitted.diff {
            value["file_change"] = value["changes"][0]["file_change"].clone();
        }
        Ok(())
    })
    .context("The host sent an unexpected result")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_parts_are_left_out_and_put_back() {
        let list = json!(["a", "b"]);
        let short = omit_known(list.clone(), &known(&list));
        assert_eq!(short, json!({ UNCHANGED: [""] }));
        assert_eq!(restore_known(short.clone(), Some(list.clone())).unwrap(), list);
        assert!(restore_known(short, None).is_err());
        // Changed, or nothing saved: everything is sent.
        let longer = json!(["a", "b", "c"]);
        assert_eq!(omit_known(longer.clone(), &known(&list)), longer);
        assert_eq!(omit_known(list.clone(), &Known::new()), list);
        assert_eq!(restore_known(list.clone(), None).unwrap(), list);

        let old = json!({"git":"x","skills":["long"]});
        let new = json!({"git":"y","skills":["long"]});
        let short = omit_known(new.clone(), &known(&old));
        assert_eq!(short, json!({"git":"y", UNCHANGED:["skills"]}));
        assert_eq!(restore_known(short, Some(old)).unwrap(), new);
    }

    #[test]
    fn streamed_output_is_left_out_only_when_the_client_has_all_of_it() {
        let mut streamed = [Streamed::default(), Streamed::default()];
        streamed[0].add(0, b"hel");
        streamed[0].add(1, b"ello");
        streamed[1].add(0, b"raw");
        let result = json!({"stdout":"hello","stderr":"cut","exit_code":0});
        for failed in [false, true] {
            let full: Reply =
                if failed { Err(format!("{result:#}")) } else { Ok(result.clone()) };
            let mut reply = full.clone();
            let omitted = pack(&mut reply, &streamed, [5, 3]);
            assert_eq!(omitted.streams, [(0, 5)]);
            assert_ne!(reply, full);
            let mut short = reply.clone();
            assert!(unpack(&mut short, &omitted, |_| Ok("hel".into())).is_err());
            unpack(&mut reply, &omitted, |_| Ok("hello".into())).unwrap();
            assert_eq!(reply, full);
            // A client that connected again has less.
            let mut reply = full.clone();
            assert!(pack(&mut reply, &streamed, [2, 3]).streams.is_empty());
        }
        let mut plain: Reply = Err("no such file".into());
        assert!(pack(&mut plain, &streamed, [5, 3]).is_empty());
        assert_eq!(plain, Err("no such file".into()));
    }

    #[test]
    fn a_repeated_diff_is_sent_once() {
        let diff = json!({"rows":[1, 2]});
        let one = json!({"file_change":diff,"changes":[{"file_change":diff}]});
        let mut reply: Reply = Ok(one.clone());
        let omitted = pack(&mut reply, &Default::default(), [0, 0]);
        assert!(omitted.diff && reply.as_ref().unwrap()["file_change"].is_null());
        unpack(&mut reply, &omitted, |_| unreachable!()).unwrap();
        assert_eq!(reply, Ok(one));
        // Several files have a summary of their own.
        let mut other: Reply = Ok(json!({"file_change":{"rows":[3]},"changes":[{"file_change":diff}]}));
        assert!(pack(&mut other, &Default::default(), [0, 0]).is_empty());
    }
}
