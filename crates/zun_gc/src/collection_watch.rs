//! Collections as a host sees them: a request for one, and a log of each.

use crate::Heap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Whether some heap of the process has a request, so that the interpreter can
/// ask after every built-in call for the price of one load.
static ANY_REQUEST: AtomicBool = AtomicBool::new(false);

/// `false` when no heap of the process was asked to collect.
#[inline]
pub fn collection_may_be_requested() -> bool {
    ANY_REQUEST.load(Ordering::Relaxed)
}

/// One collection that ran.
#[derive(Debug, Clone, Copy)]
pub struct CollectionEvent {
    /// Whether the whole heap was collected, not only the young objects.
    pub full: bool,
    pub started: Instant,
    pub duration: Duration,
}

/// How many events wait for the host before the oldest are dropped.
const KEPT: usize = 256;

#[derive(Debug, Default)]
pub(crate) struct CollectionWatch {
    requested: bool,
    /// The log is kept only once the host has asked for it.
    watching: bool,
    events: Vec<CollectionEvent>,
    count: u64,
}

impl Heap {
    /// Ask for a full collection at the next safepoint.
    pub fn request_collection(&mut self) {
        self.collection_watch.requested = true;
        ANY_REQUEST.store(true, Ordering::Relaxed);
    }

    /// Whether a collection was asked for; asking resets it.
    pub fn take_collection_request(&mut self) -> bool {
        let requested = std::mem::take(&mut self.collection_watch.requested);
        if requested {
            ANY_REQUEST.store(false, Ordering::Relaxed);
        }
        requested
    }

    /// How many collections, young and full, this heap has run.
    pub fn collection_count(&self) -> u64 {
        self.collection_watch.count
    }

    /// The collections since the last call. The first call starts the log.
    pub fn take_collection_events(&mut self) -> Vec<CollectionEvent> {
        self.collection_watch.watching = true;
        std::mem::take(&mut self.collection_watch.events)
    }

    pub(crate) fn note_collection(&mut self, full: bool, started: Instant) {
        let watch = &mut self.collection_watch;
        watch.count += 1;
        if watch.watching {
            if watch.events.len() == KEPT {
                watch.events.remove(0);
            }
            let duration = started.elapsed();
            watch.events.push(CollectionEvent { full, started, duration });
        }
    }
}
