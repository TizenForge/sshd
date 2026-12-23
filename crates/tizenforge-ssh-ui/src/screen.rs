//! The state of the window: the focus, the list of the devices, the menu of a device and the code.
use crate::link::Link;
use crate::{AppWindow, Device, Service, controls, day};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tizenforge_ssh_core::request::Action;
use tizenforge_ssh_core::status::{Key as Entry, State};
use tizenforge_system::UiSound;

pub const STEP: Duration = Duration::from_millis(250);
/// The service removes the code 7 s after the last request.
const REPEAT: Duration = Duration::from_secs(2);
/// The devices on the screen.
const VIEW: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Cancel,
    Disconnect,
    Remove,
}

impl Item {
    fn label(self) -> &'static str {
        match self {
            Item::Cancel => "Cancel",
            Item::Disconnect => "Disconnect",
            Item::Remove => "Remove",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    /// The list, or the button when SSH is off.
    Main,
    Menu {
        key: String,
        items: [Item; 2],
        index: usize,
    },
    Code {
        session: u64,
        request: Instant,
    },
}

pub struct Screen {
    ui: AppWindow,
    link: Link,
    view: View,
    /// If the switch at the top has the focus.
    switch: bool,
    /// The choice of the user, until the service has done it.
    on: Option<bool>,
    /// 0 pairs a new device, and the devices come after it.
    index: usize,
    /// The fingerprint of the selected row, so that the selection survives a change of the list. Empty for the button.
    selected: String,
    /// The fingerprint of the row that had the focus last. Right goes back to it.
    recent: String,
    top: usize,
    paused: bool,
    rows: Rc<VecModel<Device>>,
}

impl Screen {
    pub fn new(ui: AppWindow, folder: PathBuf) -> Screen {
        let link = Link::new(&folder, Instant::now());
        let mut screen = Screen {
            ui,
            link,
            view: View::Main,
            switch: false,
            on: None,
            index: 0,
            selected: String::new(),
            recent: String::new(),
            top: 0,
            paused: false,
            rows: Rc::default(),
        };
        screen.ui.set_rows(ModelRc::from(screen.rows.clone()));
        screen.arrange();
        screen.show();
        screen
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        if let View::Code { session, request } = &mut self.view
            && now.saturating_duration_since(*request) >= REPEAT
            && !self.link.busy()
        {
            *request = now;
            let action = Action::Pair(*session);
            self.link.send(action, now);
        }
        if !self.paused && !matches!(self.view, View::Code { .. }) {
            self.link.check(now);
        }
        if self.link.step(now) {
            if !self.link.busy() {
                self.on = None;
            }
            if let View::Code { session, .. } = self.view
                && let Some(State::Added(key)) = self.state(session)
            {
                self.selected = key.clone();
                self.view = View::Main;
                self.send(Action::StopPairing);
                controls::play(UiSound::Select);
            }
            if !self.running() {
                self.link.forget_pairing();
                self.view = View::Main;
                self.switch = false;
            }
            self.arrange();
            self.show();
        }
    }

    /// If the service answers.
    pub fn running(&self) -> bool {
        self.link.service() == Service::Up
    }

    fn send(&mut self, action: Action) {
        self.link.send(action, Instant::now());
    }

    fn state(&self, session: u64) -> Option<&State> {
        self.link.status.pairing.as_ref().filter(|pairing| pairing.session == session).map(|pairing| &pairing.state)
    }

    fn on(&self) -> bool {
        self.on.unwrap_or(self.link.status.on)
    }

    fn keys(&self) -> &[Entry] {
        &self.link.status.keys
    }

    /// The selected device.
    fn device(&self) -> Option<&Entry> {
        self.keys().get(self.index.checked_sub(1)?)
    }

    /// Finds the selected row again after a change of the list.
    fn arrange(&mut self) {
        let known = self.keys().iter().position(|key| key.fingerprint == self.selected);
        let index = match known {
            Some(index) => index + 1,
            None if self.selected.is_empty() => 0,
            None => self.index,
        };
        self.select(index);
        if let View::Menu { key, .. } = &self.view
            && !self.keys().iter().any(|known| known.fingerprint == *key)
        {
            self.view = View::Main;
        }
    }

    fn select(&mut self, index: usize) {
        self.index = index.min(self.keys().len());
        self.selected = self.device().map(|key| key.fingerprint.clone()).unwrap_or_default();
        if let Some(row) = self.index.checked_sub(1) {
            self.recent = self.selected.clone();
            self.top = self.top.min(row).max(self.index.saturating_sub(VIEW));
        }
        self.top = self.top.min(self.keys().len().saturating_sub(VIEW));
    }

    pub fn key(&mut self, key: Key, repeat: bool) {
        if repeat && matches!(key, Key::Ok | Key::Back) {
            return;
        }
        let before = (self.view.clone(), self.switch, self.index);
        if !self.running() && key != Key::Back {
            controls::play(UiSound::Blocked);
            return;
        }
        if key == Key::Ok {
            self.press();
            controls::play(UiSound::Select);
        } else {
            self.move_focus(key);
            controls::play(match key {
                Key::Back => UiSound::Back,
                _ if before != (self.view.clone(), self.switch, self.index) => UiSound::Move,
                _ => UiSound::Blocked,
            });
        }
        self.show();
    }

    fn move_focus(&mut self, key: Key) {
        let on = self.on();
        match (&mut self.view, key) {
            (View::Code { .. }, Key::Back) => self.close_code(),
            (View::Code { .. }, _) => {}
            (View::Menu { .. }, Key::Back) => self.view = View::Main,
            (View::Menu { index, .. }, Key::Up) => *index = 0,
            (View::Menu { index, .. }, Key::Down) => *index = 1,
            (View::Menu { .. }, _) => {}
            (View::Main, Key::Back) => _ = slint::quit_event_loop(),
            (View::Main, Key::Down) if self.switch => self.switch = false,
            (View::Main, Key::Left) if on => {
                self.switch = false;
                self.select(0);
            }
            (View::Main, _) if self.switch => {}
            (View::Main, Key::Right) if on && self.index == 0 => {
                let row = self.keys().iter().position(|key| key.fingerprint == self.recent).unwrap_or(0);
                self.select(row + 1);
            }
            (View::Main, Key::Down) if on && self.index > 0 => self.select(self.index + 1),
            (View::Main, Key::Up) if on && self.index > 1 => self.select(self.index - 1),
            (View::Main, Key::Up) if on => self.switch = true,
            (View::Main, _) => {}
        }
    }

    fn press(&mut self) {
        match self.view.clone() {
            View::Main if self.switch || !self.on() => {
                let on = !self.on();
                self.on = Some(on);
                self.switch = false;
                self.send(if on { Action::On } else { Action::Off });
            }
            View::Main => match self.device() {
                Some(key) => {
                    let first = if key.connected { Item::Disconnect } else { Item::Cancel };
                    self.view = View::Menu { key: key.fingerprint.clone(), items: [first, Item::Remove], index: 0 };
                }
                None => self.open_code(),
            },
            View::Menu { key, items, index } => {
                self.view = View::Main;
                match items[index] {
                    Item::Cancel => {}
                    Item::Disconnect => self.send(Action::Disconnect(key)),
                    Item::Remove => self.send(Action::Remove(key)),
                }
            }
            View::Code { session, .. } => {
                if matches!(self.state(session), Some(State::TooManyTries | State::TimeOver)) {
                    self.open_code();
                }
            }
        }
    }

    fn open_code(&mut self) {
        let session = self.link.number();
        self.view = View::Code { session, request: Instant::now() };
        self.send(Action::Pair(session));
    }

    fn close_code(&mut self) {
        self.view = View::Main;
        self.send(Action::StopPairing);
    }

    /// Another app covers the window, so nobody can read the code.
    pub fn pause(&mut self) {
        self.paused = true;
        if matches!(self.view, View::Code { .. }) {
            self.close_code();
            self.show();
        }
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    fn show(&mut self) {
        let ui = &self.ui;
        ui.set_on(self.on());
        ui.set_login(self.link.status.login.as_str().into());
        ui.set_problem(self.link.problem().into());
        ui.set_service(self.link.service());
        ui.set_switch_focused(self.switch);
        let now = day::now();
        let rows: Vec<Device> = self
            .keys()
            .iter()
            .map(|key| Device {
                name: key.name.as_str().into(),
                note: if key.connected { "Connected".into() } else { day::name(key.last, now).into() },
                connected: key.connected,
            })
            .collect();
        // A row that stays keeps its element, and only its focus moves.
        for (i, row) in rows.iter().enumerate() {
            match self.rows.row_data(i) {
                Some(old) if old == *row => {}
                Some(_) => self.rows.set_row_data(i, row.clone()),
                None => self.rows.push(row.clone()),
            }
        }
        while self.rows.row_count() > rows.len() {
            self.rows.remove(rows.len());
        }
        ui.set_index(self.index as i32);
        ui.set_top_row(self.top as i32);
        ui.set_menu_open(matches!(self.view, View::Menu { .. }));
        if let View::Menu { items, index, .. } = &self.view {
            ui.set_menu(ModelRc::new(VecModel::from(items.map(|item| SharedString::from(item.label())).to_vec())));
            ui.set_menu_index(*index as i32);
        }
        ui.set_code_open(matches!(self.view, View::Code { .. }));
        if let View::Code { session, .. } = self.view {
            let state = self.state(session);
            let (step, title) = match state {
                Some(State::Code(_)) => (0, "Type this code on your device"),
                Some(State::Naming) => (1, "The code is correct"),
                Some(State::TooManyTries) => (2, "Too many wrong codes"),
                Some(State::TimeOver) => (2, "The code is too old"),
                Some(State::Added(_)) | None => (3, ""),
            };
            ui.set_code_step(step);
            ui.set_code_title(title.into());
            if let Some(State::Code(code)) = state {
                let (first, second) = code.split_at_checked(3).unwrap_or((code, ""));
                ui.set_code(format!("{first} {second}").into());
            }
        }
    }
}
