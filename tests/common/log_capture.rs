use std::{
    io::{self, Write},
    sync::{Arc, LazyLock, Mutex},
};

// tracing-core 0.1.36 resolves a cold callsite's interest from the *calling
// thread's* default while exactly one `Dispatch` is registered
// (tokio-rs/tracing#2874, #3611). A parallel test with no subscriber that hits
// a callsite first caches `Interest::never()`, and a capture then sees
// nothing. A second always-live `Dispatch` keeps the registry off that
// single-dispatch path; it must be registered before any scoped one.
static ANCHOR: LazyLock<tracing::Dispatch> =
    LazyLock::new(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));

pub fn with_default<S, T>(subscriber: S, run: impl FnOnce() -> T) -> T
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    LazyLock::force(&ANCHOR);
    #[allow(clippy::disallowed_methods)]
    tracing::subscriber::with_default(subscriber, run)
}

pub fn set_default<S>(subscriber: S) -> tracing::subscriber::DefaultGuard
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    LazyLock::force(&ANCHOR);
    #[allow(clippy::disallowed_methods)]
    tracing::subscriber::set_default(subscriber)
}

struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl Write for BufferWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [`set_default`] with a buffer, for an async test that reads the lines this
/// thread logged while the guard lived.
pub fn set_default_buffered() -> (tracing::subscriber::DefaultGuard, Arc<Mutex<Vec<u8>>>) {
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer_output = Arc::clone(&output);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || BufferWriter(Arc::clone(&writer_output)))
        .with_ansi(false)
        .without_time()
        .finish();
    (set_default(subscriber), output)
}

pub fn capture_logs<T>(run: impl FnOnce() -> T) -> (T, String) {
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer_output = Arc::clone(&output);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || BufferWriter(Arc::clone(&writer_output)))
        .with_ansi(false)
        .without_time()
        .finish();
    let result = with_default(subscriber, run);
    let bytes = std::mem::take(&mut *output.lock().unwrap());
    let logs = String::from_utf8(bytes).unwrap();
    (result, logs)
}
