//! A delivery attempt belongs to one local queue row. The harness supplies
//! protocol-specific evidence of acceptance and shares the retry policy.
use serde_json::Value;
use uuid::Uuid;

pub struct Job {
    // id is visible to the recipient. row_id is only for local queue updates.
    pub row_id: i64,
    pub id: Uuid,
    pub native: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Submitted,
    Retry,
    Unknown,
}

pub fn rpc_rejected(reply: &Value) -> bool {
    reply.get("result").is_none()
        && matches!(reply["error"]["code"].as_i64(), Some(-32602..=-32600))
}

impl Outcome {
    // Once a prompt was sent, retry only a definite JSON-RPC validation
    // rejection. Internal errors and timeouts can follow real work.
    pub fn rpc(reply: &Value, progressed: bool, accepted: bool) -> Self {
        if reply.get("error").is_some() {
            if !progressed && rpc_rejected(reply) {
                return Self::Retry;
            }
            return Self::Unknown;
        }
        if accepted {
            Self::Submitted
        } else {
            Self::Unknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rpc_only_retries_rejections_before_progress() {
        for code in [-32600, -32601, -32602] {
            let reply = json!({"error":{"code":code}});
            assert_eq!(Outcome::rpc(&reply, false, false), Outcome::Retry);
            assert_eq!(Outcome::rpc(&reply, true, false), Outcome::Unknown);
        }
        for reply in [
            json!({"error":{"code":-32603}}),
            json!({"error":{"code":-32000}}),
            json!({"error":{"code":-32602},"result":{}}),
            json!({}),
        ] {
            assert_eq!(Outcome::rpc(&reply, false, false), Outcome::Unknown);
        }
    }
}
