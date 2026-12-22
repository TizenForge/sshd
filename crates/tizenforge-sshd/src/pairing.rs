//! The code that lets a new computer in. A person reads it on the TV and types it on the computer.
use std::fs::File;
use std::io::{self, Read};
use std::time::{Duration, Instant};
use tizenforge_ssh_core::status::State;

const TIME: Duration = Duration::from_secs(300);
/// The screen repeats its request each 2 s.
const SILENCE: Duration = Duration::from_secs(7);
/// The wrong answers for one code, and the codes for one opening of the screen.
const TRIES: u32 = 3;
const CODES: u32 = 3;

pub struct Pairing {
    pub session: u64,
    code: String,
    tries: u32,
    codes: u32,
    end: Instant,
    request: Instant,
    /// The connection with the correct code.
    owner: Option<u64>,
    result: Option<State>,
}

impl Pairing {
    pub fn new(session: u64, now: Instant) -> io::Result<Pairing> {
        Ok(Pairing { session, code: code()?, tries: 0, codes: 1, end: now + TIME, request: now, owner: None, result: None })
    }

    /// The screen is still open.
    pub fn keep(&mut self, now: Instant) {
        self.request = now;
    }

    /// Returns false when the screen is gone.
    pub fn step(&mut self, now: Instant) -> bool {
        if self.result.is_none() && now >= self.end {
            self.result = Some(State::TimeOver);
        }
        now.saturating_duration_since(self.request) < SILENCE
    }

    /// If a new connection can get the question.
    pub fn open(&self) -> bool {
        self.result.is_none() && self.owner.is_none()
    }

    /// Compares an answer. The correct code belongs to this connection, and it works only one time.
    pub fn answer(&mut self, connection: u64, answer: &str) -> io::Result<bool> {
        if !self.open() {
            return Ok(false);
        }
        let digits: String = answer.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        if digits == self.code {
            self.owner = Some(connection);
            return Ok(true);
        }
        self.tries += 1;
        if self.tries == TRIES {
            self.renew()?;
        }
        Ok(false)
    }

    fn renew(&mut self) -> io::Result<()> {
        if self.codes == CODES {
            self.result = Some(State::TooManyTries);
            return Ok(());
        }
        self.code = code()?;
        (self.tries, self.codes) = (0, self.codes + 1);
        Ok(())
    }

    /// If the connection can still save its key.
    pub fn owned_by(&self, connection: u64) -> bool {
        self.owner == Some(connection) && self.result.is_none()
    }

    pub fn finish(&mut self, fingerprint: String) {
        self.result = Some(State::Added(fingerprint));
    }

    /// The connection ended. If it had the correct code, the screen needs a new one.
    pub fn leave(&mut self, connection: u64) {
        if self.owned_by(connection) {
            self.owner = None;
            if self.renew().is_err() {
                self.result = Some(State::TimeOver);
            }
        }
    }

    pub fn state(&self) -> State {
        match (&self.result, self.owner) {
            (Some(result), _) => result.clone(),
            (None, Some(_)) => State::Naming,
            (None, None) => State::Code(self.code.clone()),
        }
    }
}

/// Six random digits.
fn code() -> io::Result<String> {
    const COUNT: u32 = 1_000_000;
    // The C library of the TV has no getrandom.
    let mut random = File::open("/dev/urandom")?;
    loop {
        let mut bytes = [0u8; 4];
        random.read_exact(&mut bytes)?;
        let number = u32::from_ne_bytes(bytes);
        // The last incomplete block would make some codes more frequent.
        if number < u32::MAX / COUNT * COUNT {
            return Ok(format!("{:06}", number % COUNT));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(pairing: &Pairing) -> String {
        match pairing.state() {
            State::Code(code) => code,
            state => panic!("no code: {state:?}"),
        }
    }

    fn wrong(pairing: &Pairing) -> &'static str {
        if shown(pairing) == "111111" { "222222" } else { "111111" }
    }

    #[test]
    fn the_correct_code_belongs_to_one_connection() {
        let mut pairing = Pairing::new(1, Instant::now()).unwrap();
        let code = shown(&pairing);
        assert!(code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit()));
        assert!(pairing.answer(7, &format!(" {} {} ", &code[..3], &code[3..])).unwrap());
        assert_eq!(pairing.state(), State::Naming);
        assert!(!pairing.answer(8, &code).unwrap(), "the code works one time");
        assert!(pairing.owned_by(7) && !pairing.owned_by(8) && !pairing.open());
        pairing.leave(8);
        assert!(pairing.owned_by(7));
        pairing.finish("key".into());
        pairing.leave(7);
        assert_eq!(pairing.state(), State::Added("key".into()));
    }

    #[test]
    fn a_connection_that_ends_early_uses_its_code() {
        let mut pairing = Pairing::new(1, Instant::now()).unwrap();
        for _ in 1..CODES {
            let code = shown(&pairing);
            assert!(pairing.answer(7, &code).unwrap());
            pairing.leave(7);
            assert!(pairing.open());
        }
    }

    #[test]
    fn wrong_answers_change_the_code_and_then_end_the_pairing() {
        let mut pairing = Pairing::new(1, Instant::now()).unwrap();
        for answer in 1..=TRIES * CODES {
            assert!(pairing.open(), "answer {answer}");
            let answer = wrong(&pairing);
            assert!(!pairing.answer(7, answer).unwrap());
        }
        assert_eq!(pairing.state(), State::TooManyTries);
        assert!(!pairing.open());
    }

    #[test]
    fn the_pairing_ends_with_the_time_or_the_screen() {
        let start = Instant::now();
        let mut pairing = Pairing::new(1, start).unwrap();
        assert!(pairing.step(start + Duration::from_secs(6)));
        assert!(!pairing.step(start + SILENCE), "the screen is gone");
        pairing.keep(start + TIME);
        assert!(pairing.step(start + TIME));
        assert_eq!(pairing.state(), State::TimeOver);
    }
}
