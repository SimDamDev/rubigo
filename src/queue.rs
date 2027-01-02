//! What Rubigo has to do, one app at a time: Windows refuses two setups at once.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Install,
    Update,
    /// The app runs: close it, update it, open it again.
    CloseAndUpdate,
    Remove,
}

pub struct Job {
    pub op: Op,
    /// In the queue: it starts when the ones before it are done.
    pub waiting: bool,
    pub running: bool,
    pub progress: Option<f32>,
    pub log: Vec<String>,
    pub error: Option<String>,
    /// The update failed because the app runs.
    pub in_use: bool,
    /// Rubigo waits for the setup program of this app. Setting it ends the wait, not the program.
    pub setup: Option<Arc<AtomicBool>>,
    /// Ended, but nothing proves that it worked.
    pub unsure: bool,
}

/// How a job ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Done,
    Failed,
    Unsure,
}

impl Job {
    fn new(op: Op, running: bool) -> Self {
        Self {
            op,
            waiting: !running,
            running,
            progress: None,
            log: Vec::new(),
            error: None,
            in_use: false,
            setup: None,
            unsure: false,
        }
    }

    pub fn running(op: Op) -> Self {
        Self::new(op, true)
    }

    pub fn busy(&self) -> bool {
        self.waiting || self.running
    }

    /// Ended without doing what was asked.
    pub fn failed(&self) -> bool {
        !self.busy() && self.error.is_some()
    }
}

/// The last thing done, or still to do, for each app.
pub type Jobs = Arc<Mutex<HashMap<String, Job>>>;

/// What the queue did since it was last empty.
#[derive(Default)]
pub struct Round {
    pub updated: usize,
    pub failed: Vec<String>,
    pub unsure: Vec<String>,
}

impl Round {
    /// Counts an update that just ended.
    pub fn note(&mut self, name: &str, end: End) {
        // A second try replaces the first.
        self.failed.retain(|n| n != name);
        self.unsure.retain(|n| n != name);
        match end {
            End::Done => self.updated += 1,
            End::Failed => self.failed.push(name.to_owned()),
            End::Unsure => self.unsure.push(name.to_owned()),
        }
    }

    /// "3 apps updated. Not updated: Audacity, GIMP." Nothing for a round without updates.
    pub fn line(&self) -> Option<String> {
        let mut parts = Vec::new();
        match self.updated {
            0 => {}
            1 => parts.push("1 app updated.".to_owned()),
            n => parts.push(format!("{n} apps updated.")),
        }
        if !self.failed.is_empty() {
            parts.push(format!("Not updated: {}.", self.failed.join(", ")));
        }
        if !self.unsure.is_empty() {
            parts.push(format!("To check: {}.", self.unsure.join(", ")));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

pub struct Queue {
    list: VecDeque<(String, Op)>,
    jobs: Jobs,
    pub round: Arc<Mutex<Round>>,
}

impl Queue {
    pub fn new(jobs: Jobs) -> Self {
        Self {
            list: VecDeque::new(),
            jobs,
            round: Arc::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Can the next one start now?
    pub fn ready(&self) -> bool {
        !self.is_empty() && !self.jobs.lock().unwrap().values().any(|j| j.running)
    }

    /// What was done, once nothing is left to do.
    pub fn summary(&self) -> Option<String> {
        if self.jobs.lock().unwrap().values().any(Job::busy) {
            return None;
        }
        self.round.lock().unwrap().line()
    }

    /// Put `op` in the queue, unless this app already has something to do.
    pub fn push(&mut self, id: &str, op: Op) {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.get(id).is_some_and(Job::busy) {
            return;
        }
        if !jobs.values().any(Job::busy) {
            *self.round.lock().unwrap() = Round::default();
        }
        jobs.insert(id.to_owned(), Job::new(op, false));
        self.list.push_back((id.to_owned(), op));
    }

    /// Take out of the queue what `keep` refuses.
    pub fn retain(&mut self, keep: impl Fn(&str, Op) -> bool) {
        let mut jobs = self.jobs.lock().unwrap();
        self.list.retain(|(id, op)| {
            let kept = keep(id, *op);
            if !kept {
                jobs.remove(id);
            }
            kept
        });
    }

    /// The next thing to start: none while something runs. `held`: Rubigo updates itself and is
    /// about to close, so nothing new starts.
    pub fn pop(&mut self, held: bool) -> Option<(String, Op)> {
        if held || self.jobs.lock().unwrap().values().any(|j| j.running) {
            return None;
        }
        self.list.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(q: &Queue, id: &str) {
        q.jobs.lock().unwrap().get_mut(id).unwrap().running = false;
    }

    /// What the window does with what the queue gives.
    fn start(q: &mut Queue) -> Option<String> {
        let (id, op) = q.pop(false)?;
        q.jobs.lock().unwrap().insert(id.clone(), Job::running(op));
        Some(id)
    }

    #[test]
    fn one_app_at_a_time_whatever_the_button() {
        let mut q = Queue::new(Jobs::default());
        q.push("a", Op::Update);
        q.push("b", Op::Update);
        q.push("c", Op::Install);
        assert_eq!(start(&mut q).as_deref(), Some("a"));
        assert_eq!(start(&mut q), None);
        end(&q, "a");
        assert_eq!(start(&mut q).as_deref(), Some("b"));
        assert_eq!(start(&mut q), None);
        end(&q, "b");
        assert_eq!(start(&mut q).as_deref(), Some("c"));
    }

    #[test]
    fn a_second_click_changes_nothing() {
        let mut q = Queue::new(Jobs::default());
        q.push("a", Op::Update);
        q.push("a", Op::Update);
        assert_eq!(q.len(), 1);
        start(&mut q);
        q.push("a", Op::Update);
        assert!(q.is_empty());
    }

    #[test]
    fn what_leaves_the_queue_no_longer_waits() {
        let mut q = Queue::new(Jobs::default());
        q.push("a", Op::Update);
        q.push("b", Op::Update);
        q.retain(|id, _| id == "b");
        assert!(!q.jobs.lock().unwrap().contains_key("a"));
        assert_eq!(start(&mut q).as_deref(), Some("b"));
    }

    #[test]
    fn a_job_waits_then_runs_then_ends() {
        let mut job = Job::new(Op::Update, false);
        job.error = Some("why".into());
        assert!(job.waiting && job.busy() && !job.failed());
        let mut job = Job::running(Op::Update);
        job.error = Some("why".into());
        assert!(!job.waiting && job.busy() && !job.failed());
        job.running = false;
        assert!(!job.busy() && job.failed());
        job.error = None;
        assert!(!job.failed());
    }

    #[test]
    fn the_queue_says_when_it_can_go_on_and_when_it_is_done() {
        let mut q = Queue::new(Jobs::default());
        assert!(q.is_empty() && !q.ready());
        q.push("a", Op::Update);
        q.push("b", Op::Update);
        assert!(!q.is_empty() && q.len() == 2 && q.ready());
        q.round.lock().unwrap().note("A", End::Done);
        assert_eq!(q.summary(), None);
        start(&mut q);
        assert!(!q.is_empty() && !q.ready());
        end(&q, "a");
        assert!(q.ready());
        start(&mut q);
        assert_eq!(q.summary(), None);
        end(&q, "b");
        assert!(!q.ready());
        assert_eq!(q.summary().as_deref(), Some("1 app updated."));
    }

    #[test]
    fn nothing_starts_while_rubigo_updates_itself() {
        let mut q = Queue::new(Jobs::default());
        q.push("a", Op::Update);
        assert_eq!(q.pop(true), None);
        assert_eq!(q.pop(false), Some(("a".into(), Op::Update)));
    }

    #[test]
    fn a_second_try_replaces_the_first() {
        let mut round = Round::default();
        round.note("Audacity", End::Unsure);
        assert_eq!(round.line().as_deref(), Some("To check: Audacity."));
        round.note("Audacity", End::Failed);
        round.note("Audacity", End::Failed);
        assert_eq!(round.line().as_deref(), Some("Not updated: Audacity."));
        round.note("Audacity", End::Done);
        assert_eq!(round.line().as_deref(), Some("1 app updated."));
    }

    #[test]
    fn the_round_says_what_was_not_updated() {
        let mut q = Queue::new(Jobs::default());
        q.push("a", Op::Update);
        q.round.lock().unwrap().updated = 3;
        q.round.lock().unwrap().failed.push("Audacity".into());
        q.push("b", Op::Update);
        assert_eq!(
            q.round.lock().unwrap().line().as_deref(),
            Some("3 apps updated. Not updated: Audacity.")
        );
        q.round.lock().unwrap().unsure.push("GIMP".into());
        assert_eq!(
            q.round.lock().unwrap().line().as_deref(),
            Some("3 apps updated. Not updated: Audacity. To check: GIMP.")
        );
        // Once everything is done, the next click starts a new count.
        q.retain(|_, _| false);
        q.push("c", Op::Update);
        assert_eq!(q.round.lock().unwrap().line(), None);
    }
}
