use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub struct Background<T> {
    is_unwanted: Arc<AtomicBool>,
    thread: Option<JoinHandle<T>>,
}

impl<T: Send + 'static> Background<T> {
    pub fn start(work: impl FnOnce(&AtomicBool) -> T + Send + 'static) -> Self {
        let is_unwanted = Arc::new(AtomicBool::new(false));
        let seen_inside = is_unwanted.clone();
        Self {
            is_unwanted,
            thread: Some(std::thread::spawn(move || work(&seen_inside))),
        }
    }
}

impl<T> Background<T> {
    pub fn finish(mut self) -> T {
        let thread = self.thread.take().expect("finished only once");
        match thread.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.is_unwanted.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
