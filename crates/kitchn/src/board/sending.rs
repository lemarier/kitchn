//! Answers on their way: the board runs `kitchn answer` off the UI thread,
//! so a slow answer never freezes it. Each answer under way names its
//! question; the event loop takes the outcome when it comes.

use std::sync::{Arc, mpsc};

/// How the board sends an answer: question `n` of `task`, `text`, and where
/// to say what it waits for meanwhile; what to say once it is sent (`Ok`) or
/// not (`Err`).
pub type Answerer =
    Arc<dyn Fn(&str, u32, &str, &Waits<'_>) -> Result<String, String> + Send + Sync>;

/// Takes what an answer waits for now, or `None` once it no longer does.
pub type Waits<'a> = dyn Fn(Option<&str>) + 'a;

/// What an answer's thread says.
enum News {
    /// What it waits for now, if anything.
    Waits(Option<String>),
    /// How it ended.
    Ended(Result<String, String>),
}

/// The answers under way.
#[derive(Default)]
pub struct Sending {
    under_way: Vec<UnderWay>,
}

/// One answer under way.
struct UnderWay {
    task: String,
    n: u32,
    rx: mpsc::Receiver<News>,
    /// What it waits for, once it said so.
    waits: Option<String>,
}

/// An answer whose sending ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Sent {
    /// The task that asked.
    pub task: String,
    /// The question's number.
    pub n: u32,
    /// What to say: sent (`Ok`), or not, and the question goes back on
    /// the list (`Err`).
    pub outcome: Result<String, String>,
}

impl Sending {
    /// Sends `text` as the answer to question `n` of `task` with
    /// `answerer`, on a thread of its own. An answer to that question
    /// already under way is not sent again: false.
    #[must_use]
    pub fn start(&mut self, answerer: &Answerer, task: &str, n: u32, text: &str) -> bool {
        if self.sends(task, n) {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let answerer = Arc::clone(answerer);
        let (owned, text) = (task.to_owned(), text.to_owned());
        std::thread::spawn(move || {
            let waits = |why: Option<&str>| drop(tx.send(News::Waits(why.map(str::to_owned))));
            let outcome = answerer(&owned, n, &text, &waits);
            let _ = tx.send(News::Ended(outcome));
        });
        self.under_way.push(UnderWay {
            task: task.to_owned(),
            n,
            rx,
            waits: None,
        });
        true
    }

    /// Whether an answer to question `n` of `task` is under way.
    #[must_use]
    pub fn sends(&self, task: &str, n: u32) -> bool {
        self.under_way.iter().any(|u| u.task == task && u.n == n)
    }

    /// Whether any answer is under way, to poll faster.
    #[must_use]
    pub fn busy(&self) -> bool {
        !self.under_way.is_empty()
    }

    /// The answers whose sending ended since the last call. One whose
    /// thread ended without a word may or may not have been recorded: it
    /// says so, and the question goes back on the list, where the next
    /// read shows whether it was answered.
    pub fn receive(&mut self) -> Vec<Sent> {
        let mut ended = Vec::new();
        self.under_way.retain_mut(|u| {
            let outcome = loop {
                match u.rx.try_recv() {
                    Ok(News::Waits(why)) => u.waits = why,
                    Ok(News::Ended(outcome)) => break outcome,
                    Err(mpsc::TryRecvError::Empty) => return true,
                    Err(mpsc::TryRecvError::Disconnected) => break Err(format!(
                        "not known whether Q{} was sent: the board lost its answer; look at the question",
                        u.n
                    )),
                }
            };
            ended.push(Sent {
                task: u.task.clone(),
                n: u.n,
                outcome,
            });
            false
        });
        ended
    }

    /// An answer under way whose outcome has already come, not taken
    /// yet: as several that end between two polls.
    #[cfg(test)]
    pub fn ended(&mut self, task: &str, n: u32, outcome: Result<String, String>) {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(News::Ended(outcome));
        self.under_way.push(UnderWay {
            task: task.to_owned(),
            n,
            rx,
            waits: None,
        });
    }

    /// What the first answer that waits long waits for: "Q3 waits for another
    /// kitchn command to finish". Shown beside another message too.
    #[must_use]
    pub fn waiting(&self) -> Option<String> {
        self.under_way
            .iter()
            .find_map(|u| Some(format!("Q{} waits for {}", u.n, u.waits.as_ref()?)))
    }

    /// The status line while answers are under way: "sending Q3…",
    /// "sending Q3, Q5…", then [`Sending::waiting`].
    #[must_use]
    pub fn line(&self) -> Option<String> {
        if self.under_way.is_empty() {
            return None;
        }
        let qs: Vec<String> = self.under_way.iter().map(|u| format!("Q{}", u.n)).collect();
        let sending = format!("sending {}…", qs.join(", "));
        Some(match self.waiting() {
            Some(why) => format!("{sending} {why}"),
            None => sending,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// An answerer that waits for `go` before it says `said`.
    fn held(said: Result<String, String>) -> (Answerer, mpsc::Sender<()>) {
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let answerer: Answerer = Arc::new(move |_, _, _, _| {
            let _ = wait
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv();
            said.clone()
        });
        (answerer, go)
    }

    /// Takes what ended, waiting on the answer's own thread for at most
    /// ten seconds: the bound is never what a test waits for.
    fn ended(sending: &mut Sending) -> Vec<Sent> {
        for _ in 0..1000 {
            let done = sending.receive();
            if !done.is_empty() {
                return done;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Vec::new()
    }

    #[test]
    fn an_answer_is_under_way_until_its_outcome_comes() {
        let (answerer, go) = held(Ok("sent: answered Q3".into()));
        let mut sending = Sending::default();
        assert!(sending.start(&answerer, "eu-sous", 3, "yes"));
        assert_eq!(sending.line().as_deref(), Some("sending Q3…"));
        assert!(sending.receive().is_empty(), "nothing ended yet");
        assert!(sending.busy());
        let _ = go.send(());
        assert_eq!(
            ended(&mut sending),
            vec![Sent {
                task: "eu-sous".into(),
                n: 3,
                outcome: Ok("sent: answered Q3".into())
            }]
        );
        assert!(!sending.busy());
        assert_eq!(sending.line(), None);
    }

    #[test]
    fn a_slow_answer_says_what_it_waits_for_until_it_no_longer_does() {
        // Each `go` has the answerer say the next thing.
        let (go, wait) = mpsc::channel::<Option<&'static str>>();
        let (said, heard) = mpsc::channel::<()>();
        let (wait, said) = (Mutex::new(wait), Mutex::new(said));
        let answerer: Answerer = Arc::new(move |_, _, _, waits| {
            let wait = wait.lock().unwrap_or_else(|e| unreachable!("{e}"));
            let said = said.lock().unwrap_or_else(|e| unreachable!("{e}"));
            while let Ok(why) = wait.recv() {
                waits(why);
                let _ = said.send(());
            }
            Ok("sent: answered Q3".into())
        });
        let mut sending = Sending::default();
        assert!(sending.start(&answerer, "eu-sous", 3, "yes"));
        for (why, line) in [
            (
                Some("another kitchn command to finish"),
                "sending Q3… Q3 waits for another kitchn command to finish",
            ),
            (None, "sending Q3…"),
        ] {
            let _ = go.send(why);
            assert_eq!(heard.recv(), Ok(()));
            assert_eq!(sending.receive(), []);
            assert_eq!(sending.line().as_deref(), Some(line));
        }
        drop(go);
        assert_eq!(ended(&mut sending).len(), 1);
    }

    #[test]
    fn one_question_is_never_sent_twice_at_once() {
        let (answerer, go) = held(Err("not sent: no".into()));
        let mut sending = Sending::default();
        assert!(sending.start(&answerer, "eu-sous", 3, "yes"));
        assert!(!sending.start(&answerer, "eu-sous", 3, "yes"));
        assert!(sending.start(&answerer, "eu-sous", 4, "no"));
        assert_eq!(sending.line().as_deref(), Some("sending Q3, Q4…"));
        let _ = go.send(());
        let _ = go.send(());
        let mut done = ended(&mut sending);
        if done.len() < 2 {
            done.extend(ended(&mut sending));
        }
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(done.iter().all(|s| s.outcome.is_err()));
    }

    #[test]
    fn an_answerer_that_ends_without_a_word_leaves_the_outcome_unknown() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let mut sending = Sending {
            under_way: vec![UnderWay {
                task: "eu-sous".into(),
                n: 9,
                rx,
                waits: None,
            }],
        };
        let done = sending.receive();
        assert_eq!(done.len(), 1);
        assert!(
            done[0]
                .outcome
                .as_ref()
                .is_err_and(|e| e.starts_with("not known whether Q9 was sent")),
            "{done:?}"
        );
        assert!(!sending.busy());
    }
}
