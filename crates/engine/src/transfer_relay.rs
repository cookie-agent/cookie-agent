//! In-memory, two-leg HTTP file relay. The control operation owns the lease
//! that authorized it; HTTP knows only the two single-use directional tickets.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, watch},
    time::Instant,
};

const SLOTS: usize = 8;
const CHUNK_BYTES: usize = 64 * 1024;
// A queue holds at most 256 KiB and four allocations. In addition, the HTTP
// stack may hold an incoming frame and its usual connection buffers.
const QUEUE_CHUNKS: usize = 4;
const ATTACH_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    #[error("HTTP file relay is unavailable")]
    Unavailable,
    #[error("invalid file relay ticket")]
    Ticket,
    #[error("file relay length does not match the approved size")]
    SizeMismatch,
    #[error("file relay timed out")]
    TimedOut,
    #[error("file relay disconnected")]
    Disconnected,
    #[error("file relay was cancelled")]
    Cancelled,
}

/// One daemon's live relays. Nothing here stores a path or uses the filesystem.
#[derive(Default)]
pub struct RelayBroker(Arc<Mutex<Index>>);

#[derive(Default)]
struct Index {
    listeners: usize,
    next_id: u64,
    live: HashMap<u64, Arc<Relay>>,
}

/// Counts one native listener until dropped. The last listener's exit retires
/// every relay so shutdown doesn't wait for outstanding HTTP bodies to finish.
#[must_use]
pub struct RelayListener(Arc<Mutex<Index>>);

impl Drop for RelayListener {
    fn drop(&mut self) {
        let retired = {
            let mut index = self.0.lock().expect("relay index lock");
            index.listeners -= 1;
            if index.listeners != 0 {
                return;
            }
            std::mem::take(&mut index.live)
        };
        for relay in retired.into_values() {
            relay.fail(RelayError::Unavailable);
        }
    }
}

impl RelayBroker {
    pub fn begin_listening(&self) -> RelayListener {
        self.0.lock().expect("relay index lock").listeners += 1;
        RelayListener(Arc::clone(&self.0))
    }

    /// Reserves one relay for a preapproved, known size. Requires a Tokio
    /// runtime to watch the attachment deadline and the active idle timeout.
    pub fn reserve(&self, expected: u64, max_bytes: u64) -> Result<RelayTransfer, RelayError> {
        if expected > max_bytes {
            return Err(RelayError::SizeMismatch);
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| RelayError::Unavailable)?;
        let (relay, upload_ticket, download_ticket) = {
            let mut index = self.0.lock().expect("relay index lock");
            if index.listeners == 0 || index.live.len() >= SLOTS {
                return Err(RelayError::Unavailable);
            }
            let upload_ticket = ticket()?;
            let download_ticket = ticket()?;
            let now = Instant::now();
            let id = index.next_id;
            index.next_id = id.wrapping_add(1);
            let relay = Arc::new(Relay {
                index: Arc::downgrade(&self.0),
                id,
                upload_key: ticket_key(&upload_ticket),
                download_key: ticket_key(&download_ticket),
                expected,
                max_bytes,
                attach_by: now + ATTACH_TIMEOUT,
                changed: watch::Sender::new(()),
                deadline_changed: Notify::new(),
                state: Mutex::new(State {
                    outcome: Outcome::Active,
                    receiver: false,
                    sender: false,
                    upload_eof: false,
                    accepted: 0,
                    forwarded: 0,
                    queue: VecDeque::new(),
                    last_progress: now,
                }),
            });
            index.live.insert(id, Arc::clone(&relay));
            (relay, upload_ticket, download_ticket)
        };
        runtime.spawn(Arc::clone(&relay).watch_deadline());
        Ok(RelayTransfer {
            relay,
            upload_ticket,
            download_ticket,
        })
    }

    pub fn attach_download(&self, ticket: &str) -> Result<RelayDownload, RelayError> {
        let relay = self.find(ticket, Direction::Download)?;
        relay.attach(Direction::Download)?;
        Ok(RelayDownload(relay))
    }

    pub fn attach_upload(&self, ticket: &str) -> Result<RelayUpload, RelayError> {
        let relay = self.find(ticket, Direction::Upload)?;
        relay.attach(Direction::Upload)?;
        Ok(RelayUpload(relay))
    }

    fn find(&self, ticket: &str, direction: Direction) -> Result<Arc<Relay>, RelayError> {
        // A ticket is 32 random bytes encoded with no padding. Only hashes of
        // these high-entropy secrets are compared in the daemon's index.
        if ticket.len() != 43 {
            return Err(RelayError::Ticket);
        }
        let key = ticket_key(ticket);
        let index = self.0.lock().expect("relay index lock");
        if index.listeners == 0 {
            return Err(RelayError::Unavailable);
        }
        index
            .live
            .values()
            .find(|relay| match direction {
                Direction::Upload => relay.upload_key == key,
                Direction::Download => relay.download_key == key,
            })
            .cloned()
            .ok_or(RelayError::Ticket)
    }
}

fn ticket() -> Result<String, RelayError> {
    let mut random = [0_u8; 32];
    getrandom::getrandom(&mut random).map_err(|_| RelayError::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn ticket_key(ticket: &str) -> [u8; 32] {
    Sha256::digest(ticket.as_bytes()).into()
}

#[derive(Clone, Copy)]
enum Direction {
    Upload,
    Download,
}

struct Relay {
    index: Weak<Mutex<Index>>,
    id: u64,
    upload_key: [u8; 32],
    download_key: [u8; 32],
    expected: u64,
    max_bytes: u64,
    attach_by: Instant,
    changed: watch::Sender<()>,
    deadline_changed: Notify,
    state: Mutex<State>,
}

#[derive(Clone, Copy)]
enum Outcome {
    Active,
    Failed(RelayError),
    Finished,
}

impl Outcome {
    fn active(self) -> Result<(), RelayError> {
        match self {
            Self::Active => Ok(()),
            Self::Failed(error) => Err(error),
            Self::Finished => Err(RelayError::Ticket),
        }
    }
}

struct State {
    outcome: Outcome,
    receiver: bool,
    sender: bool,
    upload_eof: bool,
    accepted: u64,
    forwarded: u64,
    queue: VecDeque<Bytes>,
    last_progress: Instant,
}

impl State {
    fn deadline(&self, attach_by: Instant) -> Instant {
        if self.receiver && self.sender {
            self.last_progress + IDLE_TIMEOUT
        } else {
            attach_by
        }
    }
}

impl Relay {
    fn attach(&self, direction: Direction) -> Result<(), RelayError> {
        let mut state = self.state.lock().expect("relay state lock");
        let now = Instant::now();
        // Do not disclose state to late/replayed tickets, even if they raced
        // removal from the index.
        if !matches!(state.outcome, Outcome::Active) || now >= state.deadline(self.attach_by) {
            return Err(RelayError::Ticket);
        }
        match direction {
            Direction::Download if !state.receiver => state.receiver = true,
            Direction::Upload if state.receiver && !state.sender => state.sender = true,
            _ => return Err(RelayError::Ticket),
        }
        self.progress(&mut state);
        self.deadline_changed.notify_one();
        Ok(())
    }

    fn progress(&self, state: &mut State) {
        state.last_progress = Instant::now();
        self.changed.send_replace(());
    }

    fn retire_and_wake(&self) {
        if let Some(index) = self.index.upgrade() {
            index
                .lock()
                .expect("relay index lock")
                .live
                .remove(&self.id);
        }
        self.changed.send_replace(());
        self.deadline_changed.notify_one();
    }

    fn mark_failed(state: &mut State, error: RelayError) {
        state.outcome = Outcome::Failed(error);
        state.queue.clear();
    }

    fn fail(&self, error: RelayError) {
        let mut state = self.state.lock().expect("relay state lock");
        if matches!(state.outcome, Outcome::Active) {
            Self::mark_failed(&mut state, error);
            drop(state);
            self.retire_and_wake();
        }
    }

    async fn watch_deadline(self: Arc<Self>) {
        loop {
            let deadline = {
                let mut state = self.state.lock().expect("relay state lock");
                if !matches!(state.outcome, Outcome::Active) {
                    return;
                }
                let deadline = state.deadline(self.attach_by);
                if deadline <= Instant::now() {
                    Self::mark_failed(&mut state, RelayError::TimedOut);
                    drop(state);
                    self.retire_and_wake();
                    return;
                }
                deadline
            };
            tokio::select! {
                // Data progress can only extend the deadline. Recompute it
                // at the old deadline instead of waking for every chunk.
                _ = self.deadline_changed.notified() => {},
                _ = tokio::time::sleep_until(deadline) => {},
            }
        }
    }
}

/// Owned by the authorized control operation, not by either HTTP request.
/// Dropping this handle (including on control disconnect) aborts both legs.
#[must_use]
pub struct RelayTransfer {
    relay: Arc<Relay>,
    upload_ticket: String,
    download_ticket: String,
}

impl RelayTransfer {
    pub fn upload_ticket(&self) -> &str {
        &self.upload_ticket
    }

    pub fn download_ticket(&self) -> &str {
        &self.download_ticket
    }

    /// Resolves on valid GET attachment, even when the response body is empty.
    pub async fn receiver_ready(&self) -> Result<(), RelayError> {
        let mut changed = self.relay.changed.subscribe();
        loop {
            {
                let state = self.relay.state.lock().expect("relay state lock");
                if let Outcome::Failed(error) = state.outcome {
                    return Err(error);
                }
                if state.receiver {
                    return Ok(());
                }
            }
            let _ = changed.changed().await;
        }
    }

    /// Exact PUT EOF verified and the GET response body drained. This is not
    /// an acknowledgement from the destination, much less a publish result.
    pub async fn completed(&self) -> Result<(), RelayError> {
        let mut changed = self.relay.changed.subscribe();
        loop {
            match self.relay.state.lock().expect("relay state lock").outcome {
                Outcome::Finished => return Ok(()),
                Outcome::Failed(error) => return Err(error),
                Outcome::Active => {}
            }
            let _ = changed.changed().await;
        }
    }

    pub fn accepted_bytes(&self) -> u64 {
        self.relay.state.lock().expect("relay state lock").accepted
    }

    pub fn forwarded_bytes(&self) -> u64 {
        self.relay.state.lock().expect("relay state lock").forwarded
    }

    pub fn failure(&self) -> Option<RelayError> {
        match self.relay.state.lock().expect("relay state lock").outcome {
            Outcome::Failed(error) => Some(error),
            Outcome::Active | Outcome::Finished => None,
        }
    }

    /// Stops both legs, then returns a conservative byte count for fallback
    /// decisions: even accepted PUT bytes not yet delivered to GET are counted.
    /// Inspect `failure()` as well: a length violation is never fallback-safe.
    pub fn cancel(&self) -> u64 {
        self.relay.fail(RelayError::Cancelled);
        self.accepted_bytes()
    }
}

impl Drop for RelayTransfer {
    fn drop(&mut self) {
        self.relay.fail(RelayError::Cancelled);
    }
}

pub struct RelayUpload(Arc<Relay>);

impl RelayUpload {
    /// If present, Content-Length must agree with the approval, not replace
    /// it. `forward` and `finish` enforce it regardless of HTTP framing.
    pub fn check_length(&self, content_length: u64) -> Result<(), RelayError> {
        if content_length != self.0.expected {
            self.0.fail(RelayError::SizeMismatch);
            return Err(RelayError::SizeMismatch);
        }
        Ok(())
    }

    pub async fn forward(&mut self, data: Bytes) -> Result<(), RelayError> {
        let mut changed = self.0.changed.subscribe();
        {
            let mut state = self.0.state.lock().expect("relay state lock");
            state.outcome.active()?;
            let end = state.accepted.checked_add(data.len() as u64);
            let Some(end) = end.filter(|&end| end <= self.0.expected && end <= self.0.max_bytes)
            else {
                Relay::mark_failed(&mut state, RelayError::SizeMismatch);
                drop(state);
                self.0.retire_and_wake();
                return Err(RelayError::SizeMismatch);
            };
            state.accepted = end;
        }
        for piece in data.chunks(CHUNK_BYTES) {
            loop {
                {
                    let mut state = self.0.state.lock().expect("relay state lock");
                    state.outcome.active()?;
                    if state.queue.len() < QUEUE_CHUNKS {
                        // Do not retain an arbitrarily large HTTP frame's
                        // backing allocation for a small piece in the queue.
                        state.queue.push_back(Bytes::copy_from_slice(piece));
                        self.0.progress(&mut state);
                        break;
                    }
                }
                let _ = changed.changed().await;
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Result<(), RelayError> {
        let mut state = self.0.state.lock().expect("relay state lock");
        state.outcome.active()?;
        let queued = state
            .queue
            .iter()
            .map(|piece| piece.len() as u64)
            .sum::<u64>();
        if state.forwarded + queued != self.0.expected {
            Relay::mark_failed(&mut state, RelayError::SizeMismatch);
            drop(state);
            self.0.retire_and_wake();
            return Err(RelayError::SizeMismatch);
        }
        state.upload_eof = true;
        self.0.progress(&mut state);
        Ok(())
    }

    /// Lets PUT stop waiting for an HTTP request body when GET disconnects,
    /// the control operation is cancelled, or the relay times out.
    pub async fn stopped(&self) -> RelayError {
        let mut changed = self.0.changed.subscribe();
        loop {
            if let Err(error) = self
                .0
                .state
                .lock()
                .expect("relay state lock")
                .outcome
                .active()
            {
                return error;
            }
            let _ = changed.changed().await;
        }
    }
}

impl Drop for RelayUpload {
    fn drop(&mut self) {
        let finished = self.0.state.lock().expect("relay state lock").upload_eof;
        if !finished {
            self.0.fail(RelayError::Disconnected);
        }
    }
}

pub struct RelayDownload(Arc<Relay>);

impl RelayDownload {
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, RelayError> {
        let mut changed = self.0.changed.subscribe();
        loop {
            {
                let mut state = self.0.state.lock().expect("relay state lock");
                match state.outcome {
                    Outcome::Failed(error) => return Err(error),
                    Outcome::Finished => return Ok(None),
                    Outcome::Active => {}
                }
                if let Some(bytes) = state.queue.pop_front() {
                    state.forwarded += bytes.len() as u64;
                    self.0.progress(&mut state);
                    return Ok(Some(bytes));
                }
                if state.upload_eof {
                    state.outcome = Outcome::Finished;
                    drop(state);
                    self.0.retire_and_wake();
                    return Ok(None);
                }
            }
            let _ = changed.changed().await;
        }
    }
}

impl Drop for RelayDownload {
    fn drop(&mut self) {
        self.0.fail(RelayError::Disconnected);
    }
}

#[cfg(test)]
mod tests;
