//! Bounded ring buffer of recent stdout/stderr lines for one managed runner.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Blueprint default: keep the most recent 100 stdout/stderr lines per runner.
pub const DEFAULT_LOG_CAPACITY: usize = 100;

/// One captured output line, kept in the order it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerLogEntry {
    /// `stdout` or `stderr`.
    pub stream: String,
    pub line: String,
}

#[derive(Debug)]
pub struct LogBuffer {
    capacity: usize,
    entries: VecDeque<RunnerLogEntry>,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
        }
    }

    /// Push one line, evicting the oldest entry once the buffer is full.
    pub fn push(&mut self, stream: &str, line: String) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(RunnerLogEntry {
            stream: stream.to_owned(),
            line,
        });
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn entries(&self) -> Vec<RunnerLogEntry> {
        self.entries.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_keeps_only_the_most_recent_lines() {
        let mut buffer = LogBuffer::new(100);
        for index in 0..150 {
            buffer.push("stdout", format!("line-{index}"));
        }
        assert_eq!(buffer.len(), 100);
        let entries = buffer.entries();
        assert_eq!(entries.first().expect("first entry").line, "line-50");
        assert_eq!(entries.last().expect("last entry").line, "line-149");
        assert!(entries.iter().all(|entry| entry.stream == "stdout"));
    }

    #[test]
    fn ring_buffer_tracks_streams_and_handles_zero_capacity() {
        let mut buffer = LogBuffer::new(0);
        buffer.push("stderr", "only".into());
        buffer.push("stdout", "latest".into());
        assert_eq!(buffer.len(), 1);
        assert_eq!(buffer.entries()[0].stream, "stdout");
    }
}
