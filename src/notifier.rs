use crate::model::TimelineEvent;

/// Pluggable notification seam. WP-01 persists and emits timeline events;
/// future IM integrations can implement this trait without changing the core.
pub trait Notifier: Send + Sync {
    /// Called after the transaction containing the event has committed.
    fn notify(&self, event: &TimelineEvent);
}

#[derive(Debug, Default)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn notify(&self, _event: &TimelineEvent) {}
}
