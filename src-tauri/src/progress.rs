use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A progress update emitted from a backend worker.
/// `percent` is a real, monotonic estimate; `None` means the work is indeterminate.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgress {
    pub operation: String,
    pub title: String,
    pub detail: String,
    pub percent: Option<u8>,
}

pub type ProgressSink = Arc<dyn Fn(TaskProgress) + Send + Sync>;

#[derive(Default)]
struct ReporterState {
    last_emit: Option<Instant>,
    last_percent: Option<u8>,
}

/// Maps local progress into nested stages while keeping percentages monotonic for the caller.
/// Updates are advisory and throttled so a large directory copy cannot flood the UI.
#[derive(Clone)]
pub struct ProgressReporter {
    sink: Option<ProgressSink>,
    operation: String,
    start: f32,
    end: f32,
    state: Arc<Mutex<ReporterState>>,
}

impl ProgressReporter {
    pub fn new(operation: &str, sink: ProgressSink) -> Self {
        Self { sink: Some(sink), operation: operation.to_string(), start: 0.0, end: 100.0, state: Arc::new(Mutex::new(ReporterState::default())) }
    }

    pub(crate) fn silent(operation: &str) -> Self {
        Self { sink: None, operation: operation.to_string(), start: 0.0, end: 100.0, state: Arc::new(Mutex::new(ReporterState::default())) }
    }

    pub(crate) fn scoped(&self, start: f32, end: f32) -> Self {
        let span = self.end - self.start;
        Self {
            sink: self.sink.clone(),
            operation: self.operation.clone(),
            start: self.start + span * start / 100.0,
            end: self.start + span * end / 100.0,
            state: self.state.clone(),
        }
    }

    fn emit(&self, percent: Option<f32>, title: &str, detail: String, force: bool) {
        let Some(sink) = self.sink.as_ref() else { return; };
        let Ok(mut state) = self.state.lock() else { return; };
        let now = Instant::now();
        if !force {
            if let Some(last) = state.last_emit {
                if now.duration_since(last) < Duration::from_millis(120) { return; }
            }
        }
        let mapped = percent.map(|p| self.start + (self.end - self.start) * p.clamp(0.0, 100.0) / 100.0);
        let rounded = mapped.map(|p| p.floor().clamp(0.0, 100.0) as u8);
        let shown = match (rounded, state.last_percent) {
            (Some(value), Some(previous)) => Some(value.max(previous)),
            (Some(value), None) => Some(value),
            (None, _) => None,
        };
        if let Some(value) = shown { state.last_percent = Some(value); }
        state.last_emit = Some(now);
        drop(state);
        sink(TaskProgress { operation: self.operation.clone(), title: title.to_string(), detail, percent: shown });
    }

    /// A measured stage; forces an update even when the percentage has not advanced.
    pub(crate) fn phase(&self, percent: f32, title: &str, detail: impl Into<String>) {
        self.emit(Some(percent), title, detail.into(), true);
    }

    /// A measured update, throttled to avoid saturating the event channel.
    pub(crate) fn step(&self, percent: f32, title: &str, detail: &str) {
        self.emit(Some(percent), title, detail.to_string(), false);
    }

    /// Start or switch to work whose remaining duration cannot be measured reliably.
    pub(crate) fn working(&self, title: &str, detail: impl Into<String>) {
        self.emit(None, title, detail.into(), true);
    }

    /// An indeterminate update carrying fresh context such as the current file count.
    pub(crate) fn tick(&self, title: &str, detail: &str) {
        self.emit(None, title, detail.to_string(), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indeterminate_then_measured_progress_is_reported_in_order() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink_events = events.clone();
        let reporter = ProgressReporter::new("sample_task", Arc::new(move |event| sink_events.lock().unwrap().push(event)));
        reporter.working("Preparing", "Waiting for files");
        reporter.tick("Preparing", "This update is throttled");
        reporter.phase(42.0, "Copying", "Halfway");
        reporter.phase(42.0, "Finishing", "Same percentage, newer stage");
        reporter.phase(100.0, "Done", "Finished");
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].operation, "sample_task");
        assert_eq!(events[0].percent, None);
        assert_eq!(events[1].percent, Some(42));
        assert_eq!(events[2].title, "Finishing");
        assert_eq!(events[2].percent, Some(42));
        assert_eq!(events[3].percent, Some(100));
    }

    #[test]
    fn silent_reporter_does_no_work() {
        let reporter = ProgressReporter::silent("quiet");
        reporter.working("Preparing", "No sink");
        reporter.phase(100.0, "Done", "No sink");
    }
}
