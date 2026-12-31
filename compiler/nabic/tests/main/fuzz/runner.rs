//! A thread that runs one input after another, watched for a hang.
//!
//! A thread per input would start a hundred thousand of them a second,
//! and the run fails once the system refuses one.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

pub struct Runner<I, O> {
    run: fn(I) -> O,
    stack: usize,
    /// The thread's inputs and answers, once it is started.
    thread: Option<(Sender<I>, Receiver<O>)>,
}

impl<I: Send + 'static, O: Send + 'static> Runner<I, O> {
    pub const fn new(run: fn(I) -> O, stack: usize) -> Self {
        Self {
            run,
            stack,
            thread: None,
        }
    }

    /// `run(input)`; `None` past `limit` (the thread is left to spin and
    /// the next input gets a new one).
    pub fn run(&mut self, input: I, limit: Duration) -> Option<O> {
        let (to, from) = self.thread.take().unwrap_or_else(|| self.start());
        to.send(input).expect("the thread waits for inputs");
        let out = from.recv_timeout(limit).ok()?;
        self.thread = Some((to, from));
        Some(out)
    }

    /// The next input gets a new thread: a panic may have left this one's
    /// state broken.
    pub fn renew(&mut self) {
        self.thread = None;
    }

    fn start(&self) -> (Sender<I>, Receiver<O>) {
        let (to, inputs) = channel::<I>();
        let (answer, from) = channel();
        let run = self.run;
        thread::Builder::new()
            .stack_size(self.stack)
            .spawn(move || {
                // Once `nabils` ran, the compile isolation's panic hook
                // parks every thread that panics but those marked so.
                nabic_tools::analysis::fatal_here();
                for i in inputs {
                    if answer.send(run(i)).is_err() {
                        break;
                    }
                }
            })
            .expect("start a thread for the inputs");
        (to, from)
    }
}
