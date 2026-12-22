//! What the service reports to the screen.
pub const FILE: &str = "ssh.status";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The ID of the last request.
    pub done: u64,
    pub on: bool,
    /// The user and the address for the command, or empty without a network.
    pub login: String,
    pub error: String,
    pub keys: Vec<Key>,
    pub pairing: Option<Pairing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub fingerprint: String,
    pub connected: bool,
    /// The Unix time of the last connection, exact to one hour, or 0.
    pub last: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// The number that the screen selected.
    pub session: u64,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Code(String),
    /// The code was correct, and the user types a name on the computer.
    Naming,
    /// The fingerprint of the new key.
    Added(String),
    TooManyTries,
    TimeOver,
}

impl Status {
    pub fn text(&self) -> String {
        let mut text = format!("done {}\non {}\n", self.done, u8::from(self.on));
        for (key, value) in [("login", &self.login), ("error", &self.error)] {
            if !value.is_empty() {
                text += &format!("{key} {}\n", value.replace('\n', " "));
            }
        }
        for key in &self.keys {
            text += &format!("key {} {} {} {}\n", key.fingerprint, u8::from(key.connected), key.last, key.name.replace('\n', " "));
        }
        if let Some(Pairing { session, state }) = &self.pairing {
            let state = match state {
                State::Code(code) => format!("code {code}"),
                State::Naming => "naming".into(),
                State::Added(key) => format!("added {key}"),
                State::TooManyTries => "tries".into(),
                State::TimeOver => "time".into(),
            };
            text += &format!("pairing {session} {state}\n");
        }
        text
    }

    pub fn parse(text: &str) -> Status {
        let mut status = Status::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once(' ')) {
            match key {
                "done" => status.done = value.parse().unwrap_or(0),
                "on" => status.on = value == "1",
                "login" => status.login = value.into(),
                "error" => status.error = value.into(),
                "key" => {
                    if let [fingerprint, connected, last, name] = value.splitn(4, ' ').collect::<Vec<_>>()[..] {
                        status.keys.push(Key {
                            fingerprint: fingerprint.into(),
                            connected: connected == "1",
                            last: last.parse().unwrap_or(0),
                            name: name.into(),
                        });
                    }
                }
                "pairing" => status.pairing = pairing(value),
                _ => {}
            }
        }
        status
    }
}

fn pairing(value: &str) -> Option<Pairing> {
    let words: Vec<&str> = value.split(' ').collect();
    let (session, rest) = words.split_first()?;
    let state = match rest {
        ["code", code] => State::Code(code.to_string()),
        ["naming"] => State::Naming,
        ["added", key] => State::Added(key.to_string()),
        ["tries"] => State::TooManyTries,
        ["time"] => State::TimeOver,
        _ => return None,
    };
    Some(Pairing { session: session.parse().ok()?, state })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_round_trips() {
        let key = |name: &str, connected, last| Key { fingerprint: "SHA256:a".into(), connected, last, name: name.into() };
        let states = [State::Code("012345".into()), State::Naming, State::Added("SHA256:b".into()), State::TooManyTries, State::TimeOver];
        for state in states {
            let status = Status {
                done: 4,
                on: true,
                login: "root@192.0.2.1".into(),
                error: "no port".into(),
                keys: vec![key("me@my laptop", true, 90), key("x", false, 0)],
                pairing: Some(Pairing { session: 9, state }),
            };
            assert_eq!(Status::parse(&status.text()), status);
        }
        assert_eq!(Status::parse(&Status::default().text()), Status::default());
    }
}
