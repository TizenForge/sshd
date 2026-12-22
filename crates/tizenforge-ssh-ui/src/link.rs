//! The connection to the service: requests to it and its status, through files in the data folder.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tizenforge_ssh_core::files;
use tizenforge_ssh_core::request::{self, Action, Request};
use tizenforge_ssh_core::status::{self, Status};

/// The service looks for a request each 250 ms.
const SILENCE: Duration = Duration::from_secs(5);

pub struct Link {
    folder: PathBuf,
    stamp: Option<(u64, i64, i64)>,
    pub status: Status,
    /// The request without an answer. The file has room for one, so the others wait.
    sent: Option<(Request, Instant)>,
    waiting: VecDeque<Action>,
    next: u64,
    silent: bool,
    error: String,
}

impl Link {
    pub fn new(folder: &Path, now: Instant) -> Link {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |time| time.as_millis() as u64);
        let mut link = Link {
            folder: folder.into(),
            stamp: None,
            // Without a report, SSH is probably on.
            status: Status { on: true, ..Status::default() },
            sent: None,
            waiting: VecDeque::new(),
            next: id,
            silent: false,
            error: String::new(),
        };
        // This request changes nothing without a code on the screen. Its answer shows that the service runs.
        link.send(Action::StopPairing, now);
        link.step(now);
        link
    }

    /// A number that no earlier start of the app used.
    pub fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn send(&mut self, action: Action, now: Instant) {
        self.waiting.push_back(action);
        self.send_next(now);
    }

    fn send_next(&mut self, now: Instant) {
        if self.sent.is_none()
            && let Some(action) = self.waiting.pop_front()
        {
            let request = Request { id: self.number(), action };
            self.write(&request);
            self.sent = Some((request, now));
        }
    }

    fn write(&mut self, request: &Request) {
        self.error.clear();
        if let Err(error) = files::replace(&self.folder, request::FILE, &request.text(), false) {
            log::error!("ssh: cannot write the request: {error}");
            self.error = format!("Cannot save the choice: {error}");
        }
    }

    /// If the service still has to do something.
    pub fn busy(&self) -> bool {
        self.sent.is_some() && !self.silent
    }

    /// Reads a new status. Returns true if there is something new to show.
    pub fn step(&mut self, now: Instant) -> bool {
        let path = self.folder.join(status::FILE);
        let stamp = files::stamp(&path);
        let mut changed = false;
        if stamp.is_some() && stamp != self.stamp {
            match files::read(&path) {
                Ok(text) => {
                    self.status = Status::parse(&text);
                    self.stamp = stamp;
                    changed = true;
                }
                Err(error) => log::warn!("ssh: cannot read the status: {error}"),
            }
        }
        match &mut self.sent {
            Some((request, _)) if request.id == self.status.done => {
                self.sent = None;
                self.silent = false;
                self.send_next(now);
                changed = true;
            }
            // A service that starts again ignores the old file, so write it again.
            Some((request, time)) if now.saturating_duration_since(*time) >= SILENCE => {
                *time = now;
                let request = request.clone();
                self.silent = true;
                self.write(&request);
                changed = true;
            }
            _ => {}
        }
        changed
    }

    /// If the service wrote a status and still answers. Without it, nobody knows the network of the TV.
    pub fn answered(&self) -> bool {
        self.stamp.is_some() && !self.silent
    }

    pub fn problem(&self) -> &str {
        match () {
            _ if !self.error.is_empty() => &self.error,
            _ if self.silent => "The SSH service does not answer.",
            _ => &self.status.error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(folder: &Path) -> Request {
        Request::parse(&files::read(&folder.join(request::FILE)).unwrap()).unwrap()
    }

    #[test]
    fn requests_go_one_after_the_other() {
        let folder = std::env::temp_dir().join(format!("ssh-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let start = Instant::now();
        let mut link = Link::new(&folder, start);
        link.send(Action::Off, start);
        let first = request(&folder);
        assert_eq!(first.action, Action::StopPairing);
        let answer = |id| files::replace(&folder, status::FILE, &Status { done: id, ..Status::default() }.text(), false).unwrap();
        answer(first.id);
        assert!(link.step(start));
        let second = request(&folder);
        assert_eq!(second.action, Action::Off);
        assert!(!link.step(start) && link.busy() && link.problem().is_empty());

        std::fs::remove_file(folder.join(request::FILE)).unwrap();
        assert!(link.step(start + SILENCE));
        assert!(!link.busy() && !link.answered() && link.problem().contains("does not answer"));
        assert_eq!(request(&folder), second, "the request comes again");
        answer(second.id);
        assert!(link.step(start + SILENCE) && link.problem().is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
