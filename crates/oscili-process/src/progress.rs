//! Progress reporting for model inference.

/// Creates progress tasks for an inference run.
pub trait ProgressReporter {
    /// Start a task with a description and an optional total number of work units.
    /// A task with no length is indeterminate.
    fn start(&self, description: &str, length: Option<usize>) -> Box<dyn ProgressTask + '_>;
}

/// A running progress bar or spinner.
///
/// Dropping an unfinished task should remove it from the display.
pub trait ProgressTask {
    /// Advance the task by this many work units.
    fn inc(&self, amount: usize);

    /// Mark the task as successfully completed.
    fn finish(self: Box<Self>);
}

/// Discard progress updates.
pub struct NoProgress;

impl ProgressReporter for NoProgress {
    fn start(&self, _: &str, _: Option<usize>) -> Box<dyn ProgressTask + '_> {
        Box::new(NoProgress)
    }
}

impl ProgressTask for NoProgress {
    fn inc(&self, _: usize) {}

    fn finish(self: Box<Self>) {}
}

pub(crate) fn with_spinner<T, E>(
    progress: &dyn ProgressReporter,
    description: &str,
    run: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let task = progress.start(description, None);
    let value = run()?;
    task.finish();
    Ok(value)
}

#[cfg(feature = "indicatif")]
mod terminal {
    use std::time::Duration;

    use indicatif::{MultiProgress, ProgressBar, ProgressFinish, ProgressStyle};

    use super::{ProgressReporter, ProgressTask};

    impl ProgressReporter for MultiProgress {
        fn start(&self, description: &str, length: Option<usize>) -> Box<dyn ProgressTask + '_> {
            let (bar, style) = match length {
                Some(length) => (
                    ProgressBar::new(length as u64),
                    "{msg} [{wide_bar:.cyan/blue}] {pos}/{len} {elapsed_precise}",
                ),
                None => (
                    ProgressBar::new_spinner(),
                    "{spinner:.cyan} {msg} {elapsed_precise}",
                ),
            };
            let bar = self.add(
                bar.with_style(ProgressStyle::with_template(style).expect("valid progress style"))
                    .with_message(description.to_owned())
                    .with_finish(ProgressFinish::AndClear),
            );
            bar.tick();
            if length.is_none() && !self.is_hidden() {
                bar.enable_steady_tick(Duration::from_millis(100));
            }
            Box::new(bar)
        }
    }

    impl ProgressTask for ProgressBar {
        fn inc(&self, amount: usize) {
            self.inc(amount as u64);
        }

        fn finish(self: Box<Self>) {
            self.finish_and_clear();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::{ProgressReporter, ProgressTask};

    #[derive(Default)]
    pub(crate) struct RecordingProgress(pub RefCell<Vec<RecordedTask>>);

    pub(crate) struct RecordedTask {
        pub description: String,
        pub length: Option<usize>,
        pub increments: Vec<usize>,
        pub finished: bool,
    }

    struct Handle<'a>(&'a RefCell<Vec<RecordedTask>>, usize);

    impl ProgressReporter for RecordingProgress {
        fn start(&self, description: &str, length: Option<usize>) -> Box<dyn ProgressTask + '_> {
            let mut tasks = self.0.borrow_mut();
            let index = tasks.len();
            tasks.push(RecordedTask {
                description: description.to_owned(),
                length,
                increments: Vec::new(),
                finished: false,
            });
            Box::new(Handle(&self.0, index))
        }
    }

    impl ProgressTask for Handle<'_> {
        fn inc(&self, amount: usize) {
            self.0.borrow_mut()[self.1].increments.push(amount);
        }

        fn finish(self: Box<Self>) {
            self.0.borrow_mut()[self.1].finished = true;
        }
    }
}
