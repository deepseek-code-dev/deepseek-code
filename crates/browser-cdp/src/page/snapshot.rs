//! `browserUse.snapshot()`: a compact, prioritized text view of the page,
//! frames of other sites and open shadow roots included, with `@N`
//! references bound to the exact element they were made for.

use super::{bounded, cdp_failed, OpError, OpResult, Spec, World};
use crate::cdp::Driver;
use crate::page::extras::Scope;
use futures::future::BoxFuture;
use futures::FutureExt;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_REFS: usize = 4000;

/// One `@N` reference: the element's node in one document of one page.
#[derive(Clone, Debug)]
pub(crate) struct Ref {
    /// The frame hops from the page to the element's document.
    pub(crate) path: Vec<Value>,
    /// That document's frame (the main frame for the page itself).
    pub(crate) frame_id: String,
    pub(crate) backend: i64,
    pub(crate) target: String,
}

/// The references of this page session. The same element keeps its number
/// across snapshots; a number is never reused for another element.
#[derive(Default)]
pub(crate) struct Refs {
    next: u32,
    items: HashMap<u32, Ref>,
    by_node: HashMap<(String, String, i64), u32>,
    order: VecDeque<u32>,
}

impl Refs {
    fn number(&mut self, item: Ref) -> u32 {
        let key = (item.target.clone(), item.frame_id.clone(), item.backend);
        if let Some(n) = self.by_node.get(&key) {
            // The path may have a better hop now; keep the newest.
            self.items.insert(*n, item);
            return *n;
        }
        self.next += 1;
        let n = self.next;
        self.items.insert(n, item);
        self.by_node.insert(key, n);
        self.order.push_back(n);
        while self.order.len() > MAX_REFS {
            if let Some(old) = self.order.pop_front() {
                if let Some(gone) = self.items.remove(&old) {
                    self.by_node.remove(&(gone.target, gone.frame_id, gone.backend));
                }
            }
        }
        n
    }

    pub(crate) fn get(&self, n: u32) -> Option<Ref> {
        self.items.get(&n).cloned()
    }
}

/// `@12` → 12.
pub(crate) fn ref_number(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('@')?;
    if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub(crate) fn stale(n: u32, why: &str) -> OpError {
    OpError::Failed {
        reason: "stale_ref",
        message: format!("STALE_REF: @{n} {why}; take a new browserUse.snapshot() and use its references (nothing was done)"),
    }
}

struct Walk {
    lines: Vec<String>,
    remaining: usize,
    total: u64,
    shown: u64,
    frames: usize,
    deadline: Instant,
}

impl Driver {
    pub(crate) async fn snapshot(&self, options: &Value, timeout: Duration) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        let limit = match &options["limit"] {
            Value::Null => 80,
            Value::Number(n) => n
                .as_u64()
                .filter(|n| (1..=400).contains(n))
                .ok_or_else(|| OpError::NotSent {
                    reason: "invalid_argument",
                    message: "limit must be 1..400".into(),
                })? as usize,
            _ => {
                return Err(OpError::NotSent {
                    reason: "invalid_argument",
                    message: "limit must be a number".into(),
                })
            }
        };
        let root = if options["scope"].is_null() {
            Value::Null
        } else {
            let scope = &options["scope"];
            let spec = if scope.is_string() {
                Spec::parse(&json!({"selector": scope}))?
            } else {
                Spec::parse(&json!({"by": scope}))?
            };
            spec.value
        };
        *self.extras.scope.lock().unwrap() = None;
        let mut walk = Walk {
            lines: Vec::new(),
            remaining: limit,
            total: 0,
            shown: 0,
            frames: 0,
            deadline,
        };
        let head = self.document(&mut walk, Vec::new(), None, 0, root).await;
        *self.extras.scope.lock().unwrap() = None;
        let head = head?;
        let mut out = Vec::new();
        out.push(format!(
            "Page: \"{}\" {}",
            bounded(head["title"].as_str().unwrap_or_default(), 100),
            self.show_url(head["url"].as_str().unwrap_or_default())
        ));
        if let Some(dialog) = head["dialog"].as_str() {
            let behind = head["behind"].as_u64().unwrap_or(0);
            out.push(format!(
                "A dialog \"{dialog}\" is open{}.",
                if behind > 0 {
                    format!("; {behind} items behind it cannot be used until it closes")
                } else {
                    String::new()
                }
            ));
        }
        out.append(&mut walk.lines);
        if walk.shown < walk.total {
            out.push(format!(
                "Showing {} of {}. More: browserUse.snapshot({{limit: 200}}) or {{scope: '<css>'}}.",
                walk.shown, walk.total
            ));
        }
        if head["closedShadow"].as_u64().unwrap_or(0) > 0 {
            out.push(format!(
                "{} component(s) may use a closed shadow root, which cannot be read.",
                head["closedShadow"]
            ));
        }
        Ok(Value::String(out.join("\n")))
    }

    /// Lists one document into `walk`; frames are listed where they are.
    fn document<'a>(
        &'a self,
        walk: &'a mut Walk,
        path: Vec<Value>,
        scope: Option<Scope>,
        depth: usize,
        root: Value,
    ) -> BoxFuture<'a, OpResult<Value>> {
        async move {
            *self.extras.scope.lock().unwrap() = scope.clone();
            let frame_id = match &scope {
                Some(s) => s.frame_id.clone(),
                None => self.main_frame_id().await?,
            };
            let world = self.world().await?;
            let mut options = json!({"limit": walk.remaining.max(1)});
            if !root.is_null() {
                options["root"] = root;
            }
            let reply = self
                .helper(&world, None, "snapshot", &[options], false)
                .await?;
            let object = reply["objectId"]
                .as_str()
                .ok_or_else(|| OpError::failed("cdp_error", "no snapshot"))?;
            let props = self.properties(object).await?;
            let data: Value = props
                .get("json")
                .and_then(|p| p["value"].as_str())
                .and_then(|t| serde_json::from_str(t).ok())
                .ok_or_else(|| OpError::failed("cdp_error", "no snapshot"))?;
            if data["error"] == "scope_not_found" {
                return Err(OpError::failed(
                    "not_found",
                    "the snapshot scope matches no element",
                ));
            }
            let els = match props.get("els").and_then(|p| p["objectId"].as_str()) {
                Some(id) => self.properties(id).await?,
                None => HashMap::new(),
            };
            walk.total += data["total"].as_u64().unwrap_or(0);
            let indent = "  ".repeat(depth);
            let target = self.target_id();
            for item in data["items"].as_array().cloned().unwrap_or_default() {
                let role = item["role"].as_str().unwrap_or("text");
                let name = item["name"].as_str().unwrap_or_default();
                let element = item["el"]
                    .as_u64()
                    .and_then(|i| els.get(&i.to_string()))
                    .and_then(|p| p["objectId"].as_str())
                    .map(str::to_owned);
                if item["kind"] == "frame" {
                    walk.shown += 1;
                    let Some(element) = element else { continue };
                    let label = if name.is_empty() { String::new() } else { format!(" \"{name}\"") };
                    if depth >= 5 || walk.frames >= 30 || Instant::now() > walk.deadline {
                        walk.lines.push(format!("{indent}frame{label} (not listed)"));
                        continue;
                    }
                    walk.frames += 1;
                    let hop = self
                        .helper(&world, Some(&element), "hopOf", &[], true)
                        .await
                        .map(|v| v["value"].clone())
                        .unwrap_or(Value::Null);
                    let entered = self.enter_frame_element(&element, "the frame").await;
                    let inner = self.scoped_frame();
                    match entered {
                        Ok(()) if !hop.is_null() => {
                            let own = inner.as_ref().and_then(|s| s.session.clone());
                            let theirs = scope.as_ref().and_then(|s| s.session.clone());
                            let note = if own.is_some() && own != theirs { " (other site)" } else { "" };
                            walk.lines.push(format!("{indent}frame{label}{note}:"));
                            let mut child = path.clone();
                            child.push(hop);
                            let listed = self
                                .document(walk, child, inner, depth + 1, Value::Null)
                                .await;
                            if let Err(error) = listed {
                                walk.lines.push(format!(
                                    "{indent}  (could not be read: {})",
                                    error.reason()
                                ));
                            }
                        }
                        Ok(()) => walk.lines.push(format!("{indent}frame{label} (not listed)")),
                        Err(error) => walk.lines.push(format!(
                            "{indent}frame{label} (not reachable: {})",
                            error.reason()
                        )),
                    }
                    *self.extras.scope.lock().unwrap() = scope.clone();
                    continue;
                }
                walk.shown += 1;
                walk.remaining = walk.remaining.saturating_sub(1);
                let mut line = String::new();
                line.push_str(&indent);
                if item["kind"] == "control" {
                    if let Some(element) = &element {
                        if let Ok(node) = self.call("DOM.describeNode", json!({"objectId": element})).await {
                            if let Some(backend) = node["node"]["backendNodeId"].as_i64() {
                                let n = self.extras.refs.lock().unwrap().number(Ref {
                                    path: path.clone(),
                                    frame_id: frame_id.clone(),
                                    backend,
                                    target: target.clone(),
                                });
                                line.push_str(&format!("@{n} "));
                            }
                        }
                    }
                }
                line.push_str(role);
                if item["level"].is_u64() {
                    line.push_str(&format!(" {}", item["level"]));
                }
                line.push_str(&format!(" \"{}\"", name.replace('"', "'")));
                if item["hidden"] == true {
                    line.push_str(" = [hidden]");
                } else if let Some(value) = item["value"].as_str() {
                    let value = if value.contains("://") { self.show_url(value) } else { value.to_owned() };
                    line.push_str(&format!(" = \"{}\"", value.replace('"', "'")));
                }
                if let Some(ctx) = item["ctx"].as_str() {
                    line.push_str(&format!(" (in {ctx})"));
                }
                if let Some(states) = item["states"].as_array() {
                    let states: Vec<&str> = states.iter().filter_map(Value::as_str).collect();
                    if !states.is_empty() {
                        line.push_str(&format!(" [{}]", states.join(", ")));
                    }
                }
                walk.lines.push(line);
            }
            Ok(data)
        }
        .boxed()
    }

    async fn properties(&self, object: &str) -> OpResult<HashMap<String, Value>> {
        let reply = self
            .call(
                "Runtime.getProperties",
                json!({"objectId": object, "ownProperties": true}),
            )
            .await
            .map_err(cdp_failed)?;
        Ok(reply["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["value"].clone())))
            .collect())
    }

    pub(crate) async fn main_frame_id(&self) -> OpResult<String> {
        let tree = self
            .call("Page.getFrameTree", json!({}))
            .await
            .map_err(cdp_failed)?;
        tree["frameTree"]["frame"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| OpError::failed("cdp_error", "no main frame"))
    }

    /// The frame hops to the document of reference `n`.
    pub(crate) fn ref_path(&self, n: u32) -> OpResult<Vec<(Spec, Option<i64>)>> {
        let Some(item) = self.extras.refs.lock().unwrap().get(n) else {
            return Err(stale(n, "is not a reference of this page"));
        };
        if item.target != self.target_id() {
            return Err(stale(n, "belongs to another tab"));
        }
        item.path
            .iter()
            .map(|hop| Spec::parse(hop).map(|spec| (spec, hop["nth"].as_i64())))
            .collect()
    }

    /// The element of reference `n` in the current scope's world, if it is
    /// still the same node of the same document.
    pub(super) async fn resolve_ref(&self, world: &World, n: u32) -> OpResult<String> {
        let Some(item) = self.extras.refs.lock().unwrap().get(n) else {
            return Err(stale(n, "is not a reference of this page"));
        };
        let frame_id = match self.scoped_frame() {
            Some(s) => s.frame_id,
            None => self.main_frame_id().await?,
        };
        if item.target != self.target_id() || item.frame_id != frame_id {
            return Err(stale(n, "was made for a frame that has been replaced"));
        }
        let node = self
            .call(
                "DOM.resolveNode",
                json!({"backendNodeId": item.backend, "executionContextId": world.context}),
            )
            .await
            .map_err(|_| stale(n, "points to an element of a document that is gone"))?;
        let Some(object) = node["object"]["objectId"].as_str() else {
            return Err(stale(n, "points to an element that is gone"));
        };
        let state = self.helper(world, Some(object), "inspect", &[], true).await?;
        if state["value"]["connected"] != true {
            return Err(stale(n, "points to an element that was removed or re-rendered"));
        }
        Ok(object.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(frame: &str, backend: i64) -> Ref {
        Ref {
            path: Vec::new(),
            frame_id: frame.into(),
            backend,
            target: "T".into(),
        }
    }

    #[test]
    fn references_are_stable_per_element_and_never_reused() {
        assert_eq!(ref_number("@12"), Some(12));
        for bad in ["@", "12", "@1a", "@-1", "@1234567890", "#@1"] {
            assert_eq!(ref_number(bad), None, "{bad}");
        }
        let mut refs = Refs::default();
        let a = refs.number(item("main", 5));
        let b = refs.number(item("main", 6));
        let c = refs.number(item("other", 5));
        assert_eq!((a, b, c), (1, 2, 3));
        assert_eq!(refs.number(item("main", 5)), 1, "the same element keeps its number");
        assert!(refs.get(4).is_none());
        let message = stale(7, "points to an element that is gone").to_string();
        assert!(message.starts_with("STALE_REF: @7") && message.contains("nothing was done"));
    }
}
