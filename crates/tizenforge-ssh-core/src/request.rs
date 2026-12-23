//! What the screen asks the service to do. The file has one request, and the status names the last one that is done.
pub const FILE: &str = "ssh.request";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    On,
    Off,
    /// Ends the connections of the key with this fingerprint.
    Disconnect(String),
    /// Also deletes the key.
    Remove(String),
    /// Shows a code. The screen repeats this request while it is open, and the code ends without it.
    Pair(u64),
    StopPairing,
    /// Changes nothing. The answer shows that the service runs.
    Check,
}

impl Request {
    pub fn text(&self) -> String {
        let id = self.id;
        match &self.action {
            Action::On => format!("{id} on"),
            Action::Off => format!("{id} off"),
            Action::Disconnect(key) => format!("{id} disconnect {key}"),
            Action::Remove(key) => format!("{id} remove {key}"),
            Action::Pair(session) => format!("{id} pair {session}"),
            Action::StopPairing => format!("{id} stop-pairing"),
            Action::Check => format!("{id} check"),
        }
    }

    pub fn parse(text: &str) -> Option<Request> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let (id, rest) = words.split_first()?;
        let action = match rest {
            ["on"] => Action::On,
            ["off"] => Action::Off,
            ["disconnect", key] => Action::Disconnect(key.to_string()),
            ["remove", key] => Action::Remove(key.to_string()),
            ["pair", session] => Action::Pair(session.parse().ok()?),
            ["stop-pairing"] => Action::StopPairing,
            ["check"] => Action::Check,
            _ => return None,
        };
        Some(Request { id: id.parse().ok()?, action })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips() {
        let key = "SHA256:abc/+".to_string();
        for action in [
            Action::On,
            Action::Off,
            Action::Disconnect(key.clone()),
            Action::Remove(key),
            Action::Pair(7),
            Action::StopPairing,
            Action::Check,
        ] {
            let request = Request { id: 5, action };
            assert_eq!(Request::parse(&request.text()), Some(request));
        }
        for text in ["", "5", "x on", "5 pair x", "5 remove", "5 remove a b"] {
            assert_eq!(Request::parse(text), None, "{text:?}");
        }
    }
}
