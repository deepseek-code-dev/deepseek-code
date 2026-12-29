//! Browser host for the shared loop. The worker owns HTTP and approval callbacks;
//! no native filesystem, process or network adapters are linked into this target.
use deepseek_code_agent_core::{drive, ToolRegistry};
use js_sys::{Array, Function, Promise};
use std::ops::ControlFlow;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
pub async fn run(request: Function, execute: Function) -> Result<String, JsValue> {
    let mut tools = ToolRegistry::default();
    for name in ["read_file", "write_file"] {
        tools.register(name, name);
    }
    let result = drive(0, Some(8), (), |round, ()| {
        let (request, execute, tools) = (&request, &execute, &tools);
        async move {
            let response = request.call1(&JsValue::NULL, &round.can_continue.into())?;
            let response = JsFuture::from(Promise::resolve(&response)).await?;
            if let Some(text) = response.as_string() {
                return Ok::<_, JsValue>(ControlFlow::Break(text));
            }
            if !round.can_continue || !Array::is_array(&response) {
                return Err("Expected a final answer".into());
            }
            let calls = Array::from(&response);
            if !(1..=8).contains(&calls.length()) {
                return Err("Invalid number of tool calls".into());
            }
            for (index, call) in calls.iter().enumerate() {
                let name = call.as_string().ok_or("Invalid tool name")?;
                let tool = tools.get(&name).ok_or("Unsupported browser tool")?;
                let done = execute.call2(&JsValue::NULL, &(*tool).into(), &index.into())?;
                JsFuture::from(Promise::resolve(&done)).await?;
            }
            Ok(ControlFlow::Continue(()))
        }
    })
    .await?;
    match result {
        ControlFlow::Break(text) => Ok(text),
        ControlFlow::Continue(()) => Err("Round limit reached".into()),
    }
}
