//! The connection to the service: requests to it and its status, through files in the data folder.
use crate::Service;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tizenforge_ssh_core::files;
use tizenforge_ssh_core::request::{self, Action, Request};
use tizenforge_ssh_core::status::{self, Status};

/// The service looks for a request each 250 ms.
const SLOW: Duration = Duration::from_secs(2);
/// The time between two writes of a request without an answer.
const REPEAT: Duration = Duration::from_secs(5);
/// The app starts a missing service each 5 s, and a start can take some seconds.
const FAILED: Duration = Duration::from_secs(20);
/// The time without a request after which the app checks the service.
const CHECK: Duration = Duration::from_secs(5);

struct Sent {
    request: Request,
    first: Instant,
    written: Instant,
}

pub struct Link {
    folder: PathBuf,
    stamp: Option<(u64, i64, i64)>,
    pub status: Status,
    /// The request without an answer. The file has room for one, so the others wait.
    sent: Option<Sent>,
    waiting: VecDeque<Action>,
    next: u64,
    service: Service,
    answer: Instant,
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
            service: Service::Starting,
            answer: now,
            error: String::new(),
        };
        link.send(Action::Check, now);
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
            self.sent = Some(Sent { request, first: now, written: now });
        }
    }

    fn write(&mut self, request: &Request) {
        self.error.clear();
        if let Err(error) = files::replace(&self.folder, request::FILE, &request.text(), false) {
            log::error!("ssh: cannot write the request: {error}");
            self.error = format!("Cannot save the choice: {error}");
        }
    }

    /// Finds a service that stopped while the user does nothing.
    pub fn check(&mut self, now: Instant) {
        if self.sent.is_none() && now.saturating_duration_since(self.answer) >= CHECK {
            self.send(Action::Check, now);
        }
    }

    /// Prevents a code that no screen shows when the service comes back.
    pub fn forget_pairing(&mut self) {
        self.waiting.retain(|action| !matches!(action, Action::Pair(_)));
        if let Some(sent) = &mut self.sent
            && matches!(sent.request.action, Action::Pair(_))
        {
            sent.request.action = Action::StopPairing;
            let request = sent.request.clone();
            self.write(&request);
        }
    }

    /// If the service still has to do something.
    pub fn busy(&self) -> bool {
        self.sent.is_some() && self.service == Service::Up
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
        // A service that starts ignores the old file and reports 0, so write the request again.
        let started = changed && self.status.done == 0;
        match &mut self.sent {
            Some(sent) if sent.request.id == self.status.done => {
                self.sent = None;
                self.answer = now;
                self.send_next(now);
                changed = true;
            }
            Some(sent) if started || now.saturating_duration_since(sent.written) >= REPEAT => {
                sent.written = now;
                let request = sent.request.clone();
                self.write(&request);
                changed = true;
            }
            _ => {}
        }
        let silence = self.sent.as_ref().map_or(Duration::ZERO, |sent| now.saturating_duration_since(sent.first));
        let service = match () {
            _ if silence >= FAILED => Service::Down,
            _ if silence >= SLOW || self.stamp.is_none() => Service::Starting,
            _ => Service::Up,
        };
        changed |= service != self.service;
        self.service = service;
        changed
    }

    pub fn service(&self) -> Service {
        self.service
    }

    pub fn problem(&self) -> &str {
        // The error in the status of a stopped service is old.
        if self.error.is_empty() && self.service == Service::Up { &self.status.error } else { &self.error }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(folder: &Path) -> Request {
        Request::parse(&files::read(&folder.join(request::FILE)).unwrap()).unwrap()
    }

    fn new_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ssh-link-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn answer(folder: &Path, done: u64) {
        files::replace(folder, status::FILE, &Status { done, ..Status::default() }.text(), false).unwrap();
    }

    #[test]
    fn requests_go_one_after_the_other() {
        let folder = new_folder("order");
        let start = Instant::now();
        let mut link = Link::new(&folder, start);
        assert!(link.service() == Service::Starting, "no service wrote a status");
        link.send(Action::Off, start);
        let first = request(&folder);
        assert_eq!(first.action, Action::Check);
        answer(&folder, first.id);
        assert!(link.step(start));
        let second = request(&folder);
        assert_eq!(second.action, Action::Off);
        assert!(!link.step(start) && link.busy());

        std::fs::remove_file(folder.join(request::FILE)).unwrap();
        assert!(link.step(start + SLOW) && !link.busy() && link.service() == Service::Starting);
        assert!(link.step(start + REPEAT));
        assert_eq!(request(&folder), second, "the request comes again");
        assert!(link.step(start + FAILED) && link.service() == Service::Down);
        answer(&folder, second.id);
        assert!(link.step(start + FAILED) && link.service() == Service::Up);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_service_that_starts_gets_the_request_at_once() {
        let folder = new_folder("start");
        let start = Instant::now();
        let mut link = Link::new(&folder, start);
        let first = request(&folder);
        std::fs::remove_file(folder.join(request::FILE)).unwrap();
        answer(&folder, 0);
        assert!(link.step(start + Duration::from_secs(1)));
        assert_eq!(request(&folder), first);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_stopped_service_is_found_and_gets_no_old_pairing() {
        let folder = new_folder("stop");
        let start = Instant::now();
        let mut link = Link::new(&folder, start);
        let first = request(&folder);
        answer(&folder, first.id);
        link.step(start);
        link.check(start);
        assert_eq!(request(&folder), first, "the answer is new");
        link.check(start + CHECK);
        let check = request(&folder);
        assert!(check.id != first.id && check.action == Action::Check);
        assert!(link.step(start + CHECK + SLOW) && link.service() == Service::Starting);

        answer(&folder, check.id);
        link.step(start + CHECK + SLOW);
        link.send(Action::Pair(1), start);
        link.send(Action::Pair(1), start);
        link.forget_pairing();
        assert_eq!(request(&folder).action, Action::StopPairing);
        assert!(link.waiting.is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
