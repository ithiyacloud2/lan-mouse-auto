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

        tokio::task::spawn_blocking(move || {
            let mut cb = match arboard::Clipboard::new() {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("clipboard unavailable: {e}");
                    return;
                }
            };

            if let Ok(initial) = cb.get_text() {
                if let Ok(mut guard) = last_clone.lock() {
                    *guard = initial;
                }
            }

            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(400));
                if cancel.is_cancelled() {
                    break;
                }
                if let Ok(text) = cb.get_text() {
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
        tokio::task::spawn_blocking(move || {
            if let Ok(mut cb) = arboard::Clipboard::new() {
                if let Err(e) = cb.set_text(text) {
                    log::debug!("failed to set clipboard text: {e}");
                }
            }
        });
    }
}
