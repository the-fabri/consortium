//! Track the sessions opened on one ACP transport. Responses can arrive out
//! of order, so the order of editor requests decides which opening is current.
use crate::delivery::rpc_rejected;
use serde_json::Value;
use std::collections::HashMap;

enum Change {
    Open(Option<String>),
    Close(String),
}

#[derive(Default)]
pub(super) struct Sessions {
    sequence: u64,
    pending: HashMap<Value, (u64, Change)>,
    last: HashMap<String, (u64, bool)>,
}

impl Sessions {
    pub(super) fn request(&mut self, request: &Value) {
        let sid = request["params"]["sessionId"].as_str();
        let change = match (request["method"].as_str(), sid) {
            (Some("session/load" | "session/resume"), sid) => Change::Open(sid.map(str::to_owned)),
            (Some("session/new" | "session/fork"), _) => Change::Open(None),
            (Some("session/close"), Some(sid)) => Change::Close(sid.to_owned()),
            _ => return,
        };
        self.sequence += 1;
        if let Some(id) = request.get("id") {
            self.pending.insert(id.clone(), (self.sequence, change));
        } else if let Change::Close(sid) = change {
            // No response will confirm a notification.
            self.last.insert(sid, (self.sequence, false));
        }
    }

    pub(super) fn response(&mut self, reply: &Value) {
        let Some((order, change)) = self.pending.remove(&reply["id"]) else {
            return;
        };
        let (sid, open) = match change {
            Change::Open(fallback)
                if reply.get("result").is_some() && reply.get("error").is_none() =>
            {
                let Some(sid) = reply["result"]["sessionId"]
                    .as_str()
                    .map(str::to_owned)
                    .or(fallback)
                else {
                    return;
                };
                (sid, true)
            }
            // A definite rejection just lifts the hold. A successful or
            // uncertain close needs a later open before we can send again.
            Change::Close(sid) if !rpc_rejected(reply) => (sid, false),
            _ => return,
        };
        let state = self.last.entry(sid).or_default();
        if order > state.0 {
            *state = (order, open);
        }
    }

    pub(super) fn ready(&self) -> impl Iterator<Item = &String> {
        self.last.iter().filter_map(|(sid, (order, open))| {
            let closing = self.pending.values().any(|(seq, change)| {
                seq > order && matches!(change, Change::Close(target) if target == sid)
            });
            (*open && !closing).then_some(sid)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closing_is_scoped_to_the_opening_and_definite_rejection_lifts_only_its_own_hold() {
        let mut sessions = Sessions::default();
        let req = |id, method| json!({"id":id,"method":method,"params":{"sessionId":"a"}});
        let success = |id| json!({"id":id,"result":{}});
        let rejected = |id| json!({"id":id,"error":{"code":-32601}});
        sessions.request(&req(1, "session/load"));
        sessions.response(&success(1));
        for id in [2, 3] {
            sessions.request(&req(id, "session/close"));
        }
        sessions.response(&rejected(2));
        assert_eq!(sessions.ready().count(), 0);
        sessions.response(&rejected(3));
        assert_eq!(sessions.ready().count(), 1);
        sessions.request(&req(4, "session/close"));
        sessions.request(&req(5, "session/resume"));
        sessions.response(&success(5));
        sessions.response(&success(4));
        assert_eq!(sessions.ready().count(), 1);
        sessions.request(&req(6, "session/load"));
        sessions.request(&req(7, "session/close"));
        sessions.response(&success(7));
        sessions.response(&success(6));
        assert_eq!(sessions.ready().count(), 0);
    }
}
