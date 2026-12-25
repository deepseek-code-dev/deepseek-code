use super::*;
#[test]
fn final_reply_skips_narration_before_the_last_tool_call() {
    let text = "I'll look first.\n\nThe answer.";
    assert_eq!(final_reply(text, "I'll look first.".len()), "The answer.");
    // A turn that ends right after a tool keeps the whole text.
    assert_eq!(final_reply(text, text.len()), text);
    assert_eq!(final_reply("", 0), "");
}

#[test]
fn recovery_result_keeps_reported_statistics_and_denials_without_summing_session_cost() {
    let previous = json!({"usage":{"input_tokens":17,"output_tokens":3,"details":{"cached_tokens":4}},
        "num_requests":2,"permission_denials":[{"tool_name":"Bash","tool_use_id":"first"}],"total_cost_usd":5});
    let next = json!({"usage":{"input_tokens":11,"output_tokens":null},"num_requests":1,
        "permission_denials":[{"tool_name":"Edit","tool_use_id":"second"}],"total_cost_usd":7});
    let payload = complete_sdk_result(
        Some(merge_attempt_results(Some(previous.clone()), Some(next))),
        7.0,
    );
    assert_eq!(payload["num_requests"], 3);
    assert_eq!(payload["permission_denials"].as_array().unwrap().len(), 2);
    assert_eq!(payload["total_cost_usd"], 7.0);
    let failed = complete_sdk_result(Some(previous), 5.0);
    assert_eq!(failed["usage"], json!({}));
    assert_eq!(payload["usage"], json!({}));
    for key in [
        "usage",
        "num_requests",
        "total_cost_usd",
        "permission_denials",
        "structured_output",
        "stop_reason",
    ] {
        assert!(failed.get(key).is_some());
        assert!(complete_sdk_result(None, 0.0).get(key).is_some());
    }
    assert_eq!(complete_sdk_result(None, 0.0)["usage"], json!({}));
}
