use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MAX_CLIPBOARD_BYTES: usize = 48 * 1024;

#[derive(Clone)]
pub struct ClipboardSync {
    last_text: Arc<Mutex<String>>,
}

impl ClipboardSync {
    pub fn start(cancel: CancellationToken) -> (Self, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let last_text = Arc::new(Mutex::new(String::new()));
        let last_clone = last_text.clone();

        std::thread::spawn(move || {
            let mut cb = loop {
                if cancel.is_cancelled() {
                    return;
                }
                match arboard::Clipboard::new() {
                    Ok(c) => break c,
                    Err(e) => {
                        log::warn!("clipboard init failed, retrying: {e}");
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            };

            if let Ok(initial) = cb.get_text() {
                if let Ok(mut guard) = last_clone.lock() {
                    *guard = initial;
                }
            }

            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(350));
                if cancel.is_cancelled() {
                    break;
                }
                match cb.get_text() {
                    Ok(text) => {
                        if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
                            continue;
                        }
                        let changed = if let Ok(mut guard) = last_clone.lock() {
                            if *guard != text {
                                *guard = text.clone();
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if changed && tx.send(text).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        log::trace!("clipboard read skipped: {e}");
                    }
                }
            }
        });

        (Self { last_text }, rx)
    }

    pub fn set_remote_text(&self, text: String) {
        if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
            return;
        }
        if let Ok(mut guard) = self.last_text.lock() {
            if *guard == text {
                return;
            }
            *guard = text.clone();
        }
        std::thread::spawn(move || {
            for attempt in 0..3 {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if cb.set_text(text.clone()).is_ok() {
                        log::info!("applied remote clipboard text ({} bytes)", text.len());
                        return;
                    }
                }
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
            log::warn!("failed to set remote clipboard text after 3 attempts");
        });
    }
}
