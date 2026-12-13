//! Connect stdin/stdout to a server's stdout/stdin. No async runtime required.
use deepseek_code_app_server_protocol::{
    json, method, serde_json, InitializeResponse, Notification, Outcome, Request, Response, Value,
};
use std::io::{self, BufRead, Write};

fn initialize(mut input: impl BufRead, mut output: impl Write) -> io::Result<String> {
    let request = Request::new(
        1,
        method::INITIALIZE,
        json!({
            "clientInfo": {"name": "example", "version": "1"}
        }),
    );
    writeln!(output, "{}", serde_json::to_string(&request)?)?;
    output.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    let response: Response<InitializeResponse> = serde_json::from_str(&line)?;
    if response.id != request.id {
        return Err(io::Error::other("unexpected response id"));
    }
    match response.outcome {
        Outcome::Success { result } => {
            let ready = Notification::<Value> {
                method: method::INITIALIZED.into(),
                params: None,
            };
            writeln!(output, "{}", serde_json::to_string(&ready)?)?;
            output.flush()?;
            Ok(result.user_agent)
        }
        Outcome::Failure { error } => Err(io::Error::other(error.message)),
    }
}

fn main() -> io::Result<()> {
    eprintln!(
        "Connected to {}",
        initialize(io::stdin().lock(), io::stdout().lock())?
    );
    Ok(())
}

#[test]
fn client_handshake() {
    let reply = br#"{"id":1,"result":{"userAgent":"test","codexHome":"/home","platformFamily":"unix","platformOs":"linux"}}"#;
    let mut sent = Vec::new();
    assert_eq!(initialize(&reply[..], &mut sent).unwrap(), "test");
    let messages = sent
        .lines()
        .map(|s| serde_json::from_str::<Value>(&s.unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages[0]["method"], "initialize");
    assert_eq!(messages[1], json!({"method":"initialized"}));
}
