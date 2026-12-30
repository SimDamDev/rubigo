//! What Rubigo has to do, one app at a time: Windows refuses two setups at once.

use std::collections::{HashMap, VecDeque};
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
        }
    }

    pub fn running(op: Op) -> Self {
        Self::new(op, true)
    }

    pub fn busy(&self) -> bool {
        self.waiting || self.running
    }
}

/// The last thing done, or still to do, for each app.
pub type Jobs = Arc<Mutex<HashMap<String, Job>>>;

/// What the queue did since it was last empty.
#[derive(Default)]
pub struct Round {
    pub updated: usize,
    pub failed: Vec<String>,
}

impl Round {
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

    /// The next thing to start: none while something runs.
    pub fn pop(&mut self) -> Option<(String, Op)> {
        if self.jobs.lock().unwrap().values().any(|j| j.running) {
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
        let (id, op) = q.pop()?;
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
        // Once everything is done, the next click starts a new count.
        q.retain(|_, _| false);
        q.push("c", Op::Update);
        assert_eq!(q.round.lock().unwrap().line(), None);
    }
}
