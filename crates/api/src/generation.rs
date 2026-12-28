//! Monotonic generation tracking for zero-copy cross-thread borrowed slices.

use std::collections::VecDeque;

/// Allocates monotonic generation ids and tracks the host's `released_generation` watermark.
#[derive(Debug, Default)]
pub struct GenerationAllocator {
    current: u64,
    last_released: u64,
}

impl GenerationAllocator {
    /// Creates an allocator starting at generation `0`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            current: 0,
            last_released: 0,
        }
    }

    /// Returns the most recently allocated generation id.
    #[must_use]
    pub const fn current(&self) -> u64 {
        self.current
    }

    /// Returns the highest generation known to have been released by all readers.
    #[must_use]
    pub const fn last_released(&self) -> u64 {
        self.last_released
    }

    /// Reports whether `generation` is safe to reclaim or mutate.
    #[must_use]
    pub const fn is_released(&self, generation: u64) -> bool {
        generation <= self.last_released
    }

    /// Advances the released watermark, clamped to `current`.
    pub fn advance_released(&mut self, released_generation: u64) -> u64 {
        let clamped = released_generation.min(self.current);
        self.last_released = self.last_released.max(clamped);
        self.last_released
    }

    /// Allocates the next monotonic generation id.
    ///
    /// # Panics
    /// Panics if the `u64` generation counter overflows.
    #[must_use]
    pub fn allocate(&mut self) -> u64 {
        let Some(next) = self.current.checked_add(1) else {
            panic!("generation counter overflow");
        };
        self.current = next;
        next
    }
}

#[derive(Debug)]
struct RetiredEntry<T> {
    generation: u64,
    value: T,
}

/// Holds retired backing buffers until the reader watermark passes their generation.
#[derive(Debug)]
pub struct RetireQueue<T> {
    entries: VecDeque<RetiredEntry<T>>,
}

impl<T> Default for RetireQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RetireQueue<T> {
    /// Creates an empty retire queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    /// Number of retired entries awaiting reclamation.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Retires `value` under `generation` and returns a shared reference to the stored entry.
    pub fn push(&mut self, generation: u64, value: T) -> &T {
        let idx = if self
            .entries
            .back()
            .is_none_or(|back| generation >= back.generation)
        {
            self.entries.push_back(RetiredEntry { generation, value });
            self.entries.len() - 1
        } else {
            let idx = self
                .entries
                .partition_point(|entry| entry.generation <= generation);
            self.entries.insert(idx, RetiredEntry { generation, value });
            idx
        };
        &self.entries[idx].value
    }

    /// Drops and returns all entries with `generation <= released_generation`.
    pub fn drain_released(&mut self, released_generation: u64) -> Vec<T> {
        let mut out = Vec::new();
        while self
            .entries
            .front()
            .is_some_and(|front| front.generation <= released_generation)
        {
            if let Some(entry) = self.entries.pop_front() {
                out.push(entry.value);
            }
        }
        out
    }
}
