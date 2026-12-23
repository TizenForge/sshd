//! Obeys the requests of the screen, listens on the port, and reports the status.
use crate::keys;
use crate::pairing::Pairing;
use crate::server::{self, ServerState};
use russh::server::Config;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tizenforge_ssh_core::files;
use tizenforge_ssh_core::login;
use tizenforge_ssh_core::request::{self, Action, Request};
use tizenforge_ssh_core::status::{self, Key, Status};
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// `off` keeps the port closed, also after a restart of the TV.
const CONFIG: &str = "ssh.conf";
/// The time of the last connection of each key.
const LAST: &str = "ssh.last";
const LAST_STEP: u64 = 3600;
const RETRY: Duration = Duration::from_secs(2);
const ADDRESS: Duration = Duration::from_secs(5);
/// The clock of the TV starts in the year 1970.
const CLOCK: u64 = 1_700_000_000;

type Stamp = Option<(u64, i64, i64)>;

pub struct Control {
    folder: PathBuf,
    staging: PathBuf,
    port: u16,
    config: Arc<Config>,
    state: Arc<ServerState>,
    runtime: Handle,
    on: bool,
    listener: Option<JoinHandle<()>>,
    error: String,
    retry: Instant,
    done: u64,
    request: Stamp,
    keys_stamp: Stamp,
    /// The fingerprints and the names.
    keys: Vec<(String, String)>,
    last: BTreeMap<String, u64>,
    login: String,
    address: Instant,
    written: String,
}

impl Control {
    pub fn new(folder: &Path, port: u16, config: Arc<Config>, state: Arc<ServerState>, runtime: Handle, staging: &Path) -> Control {
        let now = Instant::now();
        Control {
            on: files::read(&folder.join(CONFIG)).map_or(true, |text| text.trim() != "off"),
            // A request from before the start is old.
            request: files::stamp(&folder.join(request::FILE)),
            last: last(&files::read(&folder.join(LAST)).unwrap_or_default()),
            folder: folder.into(),
            staging: staging.into(),
            port,
            config,
            state,
            runtime,
            listener: None,
            error: String::new(),
            retry: now,
            done: 0,
            keys_stamp: None,
            keys: Vec::new(),
            login: String::new(),
            address: now,
            written: String::new(),
        }
    }

    pub fn step(&mut self) {
        let now = Instant::now();
        self.import_staged();
        let stamp = files::stamp(&self.folder.join(request::FILE));
        if stamp != self.request {
            self.request = stamp;
            match files::read(&self.folder.join(request::FILE)).ok().and_then(|text| Request::parse(&text)) {
                Some(request) => {
                    self.obey(request.action, now);
                    self.done = request.id;
                }
                None => log::warn!("sshd: the request of the screen is not valid"),
            }
        }
        self.state.pairing().take_if(|pairing| !pairing.step(now));
        self.listen(now);
        if now >= self.address {
            self.address = now + ADDRESS;
            self.login = address().map(|address| login(&self.state.user.name, &address.to_string(), self.port)).unwrap_or_default();
        }
        self.read_keys();
        self.record_logins();
        self.report();
    }

    fn import_staged(&mut self) {
        match keys::import_staged(&self.folder, &self.staging) {
            Ok(0) => {}
            Ok(count) => log::info!("sshd: imported {count} staged bootstrap keys"),
            Err(error) => log::warn!("sshd: cannot import staged bootstrap keys: {error}"),
        }
    }

    fn obey(&mut self, action: Action, now: Instant) {
        let result = match action {
            // The error of an earlier request stays on the screen.
            Action::Check => return,
            Action::On => self.switch(true, now),
            Action::Off => self.switch(false, now),
            Action::Disconnect(key) => {
                self.state.disconnect(Some(&key));
                Ok(())
            }
            Action::Remove(key) => {
                let result = keys::remove(&self.folder, &key);
                self.state.disconnect(Some(&key));
                result
            }
            Action::Pair(session) => self.pair(session, now),
            Action::StopPairing => {
                *self.state.pairing() = None;
                Ok(())
            }
        };
        self.error = result.err().map(|error| format!("Cannot save the change: {error}")).unwrap_or_default();
        if !self.error.is_empty() {
            log::error!("sshd: {}", self.error);
        }
    }

    fn switch(&mut self, on: bool, now: Instant) -> std::io::Result<()> {
        self.on = on;
        self.retry = now;
        if !on {
            log::info!("sshd: off");
            if let Some(listener) = self.listener.take() {
                listener.abort();
            }
            *self.state.pairing() = None;
            self.state.disconnect(None);
        }
        files::replace(&self.folder, CONFIG, if on { "on\n" } else { "off\n" }, true)
    }

    fn pair(&mut self, session: u64, now: Instant) -> std::io::Result<()> {
        let mut pairing = self.state.pairing();
        match pairing.as_mut() {
            Some(pairing) if pairing.session == session => pairing.keep(now),
            _ if self.on => *pairing = Some(Pairing::new(session, now)?),
            _ => {}
        }
        Ok(())
    }

    fn listen(&mut self, now: Instant) {
        if self.listener.as_ref().is_some_and(|task| task.is_finished()) {
            log::error!("sshd: the server task ended");
            self.listener = None;
        }
        if !self.on || self.listener.is_some() || now < self.retry {
            return;
        }
        self.retry = now + RETRY;
        match self.runtime.block_on(TcpListener::bind(("0.0.0.0", self.port))) {
            Ok(listener) => {
                log::info!("sshd: listening on 0.0.0.0:{}", self.port);
                self.error.clear();
                self.listener = Some(self.runtime.spawn(server::serve(listener, self.config.clone(), self.state.clone())));
            }
            Err(error) => {
                let error = format!("Cannot listen on port {}: {error}", self.port);
                if self.error != error {
                    log::error!("sshd: {error}");
                }
                self.error = error;
            }
        }
    }

    /// `tizenforge setup` and the user can also change the file.
    fn read_keys(&mut self) {
        let stamp = files::stamp(&self.folder.join(keys::FILE));
        if stamp.is_some() && stamp == self.keys_stamp {
            return;
        }
        self.keys_stamp = stamp;
        match keys::list(&self.folder) {
            Ok(entries) => self.keys = entries.into_iter().map(|entry| (keys::fingerprint(&entry.key), entry.name)).collect(),
            Err(error) => log::warn!("sshd: {}: {error}", keys::FILE),
        }
    }

    /// Writes at most one time each hour for a key, because the flash memory wears out.
    fn record_logins(&mut self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
        let mut logins = self.state.take_logins();
        logins.append(&mut self.state.connected());
        if now < CLOCK {
            return;
        }
        let mut changed = false;
        for key in logins {
            if self.last.get(&key).is_none_or(|last| now.abs_diff(*last) >= LAST_STEP) {
                self.last.insert(key, now);
                changed = true;
            }
        }
        if changed {
            self.last.retain(|key, _| self.keys.iter().any(|(known, _)| known == key));
            let text: String = self.last.iter().map(|(key, time)| format!("{key} {time}\n")).collect();
            if let Err(error) = files::replace(&self.folder, LAST, &text, false) {
                log::warn!("sshd: {LAST}: {error}");
            }
        }
    }

    fn report(&mut self) {
        let connected = self.state.connected();
        let key = |(fingerprint, name): &(String, String)| Key {
            fingerprint: fingerprint.clone(),
            connected: connected.contains(fingerprint),
            last: self.last.get(fingerprint).copied().unwrap_or(0),
            name: name.clone(),
        };
        let pairing = self.state.pairing().as_ref().map(|pairing| status::Pairing { session: pairing.session, state: pairing.state() });
        let status = Status {
            done: self.done,
            on: self.on,
            login: self.login.clone(),
            error: self.error.clone(),
            keys: self.keys.iter().map(key).collect(),
            pairing,
        };
        let text = status.text();
        if text != self.written {
            match files::replace(&self.folder, status::FILE, &text, false) {
                Ok(()) => self.written = text,
                Err(error) => log::warn!("sshd: cannot write the status: {error}"),
            }
        }
    }
}

fn last(text: &str) -> BTreeMap<String, u64> {
    text.lines().filter_map(|line| line.split_once(' ')).filter_map(|(key, time)| Some((key.into(), time.parse().ok()?))).collect()
}

/// The address in the home network. A UDP socket selects it without a packet.
fn address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(address) if !address.is_unspecified() => Some(address),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tests::{new_key, temp_dir};
    use crate::tools::ToolPackages;
    use russh::keys::PublicKeyBase64;
    use std::net::TcpStream;
    use tizenforge_ssh_core::status::State;

    struct Fixture {
        folder: PathBuf,
        port: u16,
        runtime: tokio::runtime::Runtime,
        control: Control,
        next: u64,
    }

    fn control(folder: &Path, port: u16, runtime: &Handle) -> Control {
        let state = ServerState::new(folder, server::current_user(), ToolPackages::new(folder, "test"), None);
        Control::new(folder, port, Arc::new(server::config(new_key())), Arc::new(state), runtime.clone(), &folder.join("bootstrap.pub"))
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let folder = temp_dir(name);
            let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let control = control(&folder, port, runtime.handle());
            Fixture { folder, port, runtime, control, next: 100 }
        }

        fn status(&mut self) -> Status {
            self.control.step();
            Status::parse(&files::read(&self.folder.join(status::FILE)).unwrap())
        }

        fn ask(&mut self, action: Action) -> Status {
            self.next += 1;
            files::replace(&self.folder, request::FILE, &Request { id: self.next, action }.text(), false).unwrap();
            let status = self.status();
            assert_eq!(status.done, self.next);
            status
        }

        fn listens(&self) -> bool {
            TcpStream::connect(("127.0.0.1", self.port)).is_ok()
        }
    }

    #[test]
    fn the_switch_closes_the_port_and_stays_after_a_restart() {
        let mut fixture = Fixture::new("control-switch");
        assert!(fixture.status().on && fixture.listens(), "SSH is on without a choice");
        assert!(!fixture.ask(Action::Off).on);
        let closed = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !fixture.listens()
        });
        assert!(closed);
        fixture.control = control(&fixture.folder, fixture.port, fixture.runtime.handle());
        let status = fixture.status();
        assert!(!status.on && status.done == 0 && !fixture.listens(), "an old request has no effect");
        assert!(fixture.ask(Action::Pair(1)).pairing.is_none(), "no code while SSH is off");
        assert!(fixture.ask(Action::On).on && fixture.listens());
    }

    #[test]
    fn a_code_stays_for_one_opening_of_the_screen() {
        let mut fixture = Fixture::new("control-pair");
        let first = fixture.ask(Action::Pair(1)).pairing.unwrap();
        assert!(matches!(first.state, State::Code(_)));
        assert_eq!(fixture.ask(Action::Pair(1)).pairing.unwrap(), first);
        assert_eq!(fixture.ask(Action::Pair(2)).pairing.unwrap().session, 2);
        assert_eq!(fixture.ask(Action::StopPairing).pairing, None);
    }

    #[test]
    fn a_staged_key_is_imported_while_the_service_runs() {
        let mut fixture = Fixture::new("control-staged");
        let key = new_key();
        let text = format!("{} {}\n", key.public_key().algorithm(), key.public_key().public_key_base64());
        std::fs::write(fixture.folder.join("bootstrap.pub"), text).unwrap();
        let status = fixture.status();
        assert_eq!(status.keys.len(), 1);
        assert!(keys::allows(&fixture.folder, key.public_key()));
        assert!(!fixture.folder.join("bootstrap.pub").exists());
    }

    #[test]
    fn a_check_keeps_the_error() {
        let mut fixture = Fixture::new("control-check");
        fixture.status();
        fixture.control.error = "Cannot save the change".into();
        assert_eq!(fixture.ask(Action::Check).error, "Cannot save the change");
    }

    #[test]
    fn the_status_has_the_keys_and_remove_deletes_one() {
        let mut fixture = Fixture::new("control-keys");
        let (first, second) = (new_key(), new_key());
        keys::add(&fixture.folder, first.public_key(), "laptop").unwrap();
        keys::add(&fixture.folder, second.public_key(), "desk").unwrap();
        let names = |status: &Status| status.keys.iter().map(|key| key.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&fixture.status()), ["laptop", "desk"]);
        assert_eq!(names(&fixture.ask(Action::Remove(keys::fingerprint(first.public_key())))), ["desk"]);
        assert!(!keys::allows(&fixture.folder, first.public_key()));
        assert_eq!(last("a 5\nb x\n"), BTreeMap::from([("a".to_string(), 5)]));
    }
}
