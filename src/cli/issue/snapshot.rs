use super::IssueSummary;
use std::io::Write;

fn encode(provider: &str, number: u64, summary: &IssueSummary) -> Result<String, &'static str> {
    if number == 0 || summary.number != number {
        return Err("provider returned an invalid or mismatched issue number");
    }
    let mut payload = serde_json::json!({
        "schema": "phasegent.issue.v1",
        "provider": provider,
        "issue": {
            "number": summary.number.to_string(),
            "title": summary.title,
            "state": summary.state,
            "body": summary.body,
        }
    })
    .to_string();
    payload.push('\n');
    if payload.len() > 65_536 {
        return Err("issue snapshot exceeds 65536 UTF-8 bytes including the final newline");
    }
    Ok(payload)
}

pub(super) fn print(provider: &str, number: u64, summary: &IssueSummary) -> i32 {
    let result = encode(provider, number, summary).and_then(|payload| {
        std::io::stdout()
            .lock()
            .write_all(payload.as_bytes())
            .map_err(|_| "failed to write issue snapshot")
    });
    match result {
        Ok(()) => 0,
        Err(message) => crate::cli::structured_error(
            serde_json::json!({"kind":"snapshot", "operation":"issue snapshot", "message":message}),
            1,
        ),
    }
}
