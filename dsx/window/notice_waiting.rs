//! The programs of a guest that wait for a part of its system, which cannot come as the computer has no connection or
//! the publisher's server cannot be reached: the user is told of each, and may try again or close it.
//!
//! The kernel says when a program begins to wait, and when it no longer does ([`Bringing::on_waits`]). Nothing here
//! looks after them, and nothing waits for a time to pass.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use dsx_files::folder::{Bringing, Waiter, Waits};

use crate::notice::{About, Answer, Notice};

/// Has the user told, and calls the other with the answer.
type Shows = Box<dyn Fn(&About, Answered) -> Result<Told, String> + Send + Sync>;
type Answered = Box<dyn FnOnce(Answer) + Send>;
/// What the user is told, for as long as this is there.
type Told = Box<dyn Send>;

struct One {
    waiter: Waiter,
    /// What the user sees. None after an answer.
    notice: Option<Told>,
    /// Which notice it is: an answer to one before counts no more.
    turn: u64,
    /// The user closed it without an answer, and is not asked again.
    is_closed: bool,
}

struct Waiting {
    guest: String,
    by: Weak<Bringing>,
    shows: Shows,
    all: Mutex<BTreeMap<u64, One>>,
}

/// Has the user told of the programs of `guest` that wait for what `by` brings, by the program `program` that shows
/// notices.
pub fn tell(guest: &str, by: &Arc<Bringing>, program: PathBuf) {
    let shows: Shows = Box::new(move |about, answered| {
        let notice = Notice::show(&program, about, answered)?;
        Ok(Box::new(notice))
    });
    let waiting = Arc::new(Waiting {
        guest: guest.to_owned(),
        by: Arc::downgrade(by),
        shows,
        all: Mutex::default(),
    });
    by.on_waits(move |what| waiting.hear(what));
}

impl Waiting {
    fn hear(self: &Arc<Self>, what: Waits) {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        match what {
            Waits::Begins(waiter) => {
                let number = waiter.number;
                let one = One {
                    waiter,
                    notice: None,
                    turn: 0,
                    is_closed: false,
                };
                self.show(all.entry(number).or_insert(one));
            }
            Waits::Ends(number) => {
                all.remove(&number);
            }
            Waits::StillAway => {
                let again = all.values_mut();
                let again = again.filter(|one| one.notice.is_none() && !one.is_closed);
                again.for_each(|one| self.show(one));
            }
        }
    }

    fn show(self: &Arc<Self>, one: &mut One) {
        one.turn += 1;
        let about = About::Waits {
            name: one.waiter.name.clone(),
            guest: self.guest.clone(),
            number: one.waiter.seen,
            at_terminal: one.waiter.at_terminal,
        };
        let (of, number, turn) = (Arc::clone(self), one.waiter.number, one.turn);
        let answered = Box::new(move |answer| of.answered(number, turn, answer));
        match (self.shows)(&about, answered) {
            Ok(notice) => one.notice = Some(notice),
            Err(why) => eprintln!("nobody is told that {} waits: {why}", one.waiter.name),
        }
    }

    fn answered(&self, number: u64, turn: u64, answer: Answer) {
        {
            let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
            let one = all.get_mut(&number).filter(|one| one.turn == turn);
            // It waits no more, which is why the notice went.
            let Some(one) = one else {
                return;
            };
            one.notice = None;
            one.is_closed = matches!(answer, Answer::Closed | Answer::Unseen);
        }
        let Some(by) = self.by.upgrade() else {
            return;
        };
        match answer {
            Answer::First => by.try_again(),
            Answer::Second => by.close(number),
            Answer::Closed | Answer::Unseen => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Sender};

    /// A notice that says when it is taken back.
    struct Fake(Sender<&'static str>);

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.0.send("gone");
        }
    }

    #[test]
    fn x_fr37_each_program_that_waits_has_one_notice_until_it_goes_on() {
        let (say, said) = channel();
        let (asks, asked) = channel::<Answered>();
        let shows: Shows = Box::new(move |about, answered| {
            let About::Waits { name, number, .. } = about else {
                panic!("{about:?}");
            };
            assert_eq!((name.as_str(), *number), ("python3", 7));
            say.send("shown").unwrap();
            asks.send(answered).unwrap();
            Ok(Box::new(Fake(say.clone())))
        });
        let waiting = Arc::new(Waiting {
            guest: "ubuntu-24.04".into(),
            by: Weak::new(),
            shows,
            all: Mutex::default(),
        });
        let waiter = Waiter {
            number: 70,
            seen: 7,
            at_terminal: false,
            name: "python3".into(),
        };
        let news = || said.try_iter().collect::<Vec<_>>();
        waiting.hear(Waits::Begins(waiter.clone()));
        // Another piece of its cannot come either, which is no news.
        waiting.hear(Waits::StillAway);
        assert_eq!(news(), ["shown"]);
        // The user tries again, and it leads nowhere.
        let answer = asked.recv().unwrap();
        answer(Answer::First);
        assert_eq!(news(), ["gone"]);
        waiting.hear(Waits::StillAway);
        assert_eq!(news(), ["shown"]);
        // It goes on, and the answer that ends the notice then counts for nobody.
        waiting.hear(Waits::Ends(70));
        assert_eq!(news(), ["gone"]);
        asked.recv().unwrap()(Answer::Closed);

        // Who closes the notice is not asked again.
        waiting.hear(Waits::Begins(waiter));
        asked.recv().unwrap()(Answer::Closed);
        waiting.hear(Waits::StillAway);
        assert_eq!(news(), ["shown", "gone"]);
    }
}
