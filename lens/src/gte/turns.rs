// SPDX-License-Identifier: Apache-2.0

//! Grant one model call at a time. The session mutex alone cannot give a
//! queued small request precedence over a bulk caller taking the lock again.
use super::BackendError;
use std::sync::{Condvar, Mutex};

#[derive(Default)]
struct State {
    next: [u64; 2],
    serving: [u64; 2],
    running: bool,
    preferred: usize,
}

#[derive(Default)]
pub(super) struct Turns {
    state: Mutex<State>,
    changed: Condvar,
}

pub(super) struct Turn<'a>(&'a Turns);

impl Turns {
    pub(super) fn enter(&self, small: bool) -> Result<Turn<'_>, BackendError> {
        let class = usize::from(!small);
        let mut state = self.state.lock().map_err(|_| BackendError::Unavailable)?;
        let ticket = state.next[class];
        state.next[class] = ticket.wrapping_add(1);
        while state.running
            || state.serving[class] != ticket
            || (state.preferred != class && state.next[1 - class] != state.serving[1 - class])
        {
            state = self
                .changed
                .wait(state)
                .map_err(|_| BackendError::Unavailable)?;
        }
        state.running = true;
        state.serving[class] = ticket.wrapping_add(1);
        state.preferred = 1 - class;
        Ok(Turn(self))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.running = false;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn waiting_small_gets_next_group_then_bulk_progresses() {
        let turns = Turns::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let first = turns.enter(false).unwrap();
            for small in [false, true, true] {
                let turns = &turns;
                let tx = tx.clone();
                scope.spawn(move || {
                    let _turn = turns.enter(small).unwrap();
                    tx.send(small).unwrap();
                });
            }
            let end = Instant::now() + Duration::from_secs(5);
            while turns.state.lock().unwrap().next != [2, 2] {
                assert!(Instant::now() < end);
                std::thread::yield_now();
            }
            drop(first);
            for want in [true, false, true] {
                assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), want);
            }
        });
    }
}
