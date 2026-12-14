//! Film mode for README recordings: while it runs, every frame the script
//! draws is also saved, so a drag, a run of keystrokes or an animation shows
//! its steps instead of only the frame after it.
//!
//! `film <prefix>` starts it (files `<prefix>000.png`, `<prefix>001.png`, …),
//! `film-hold <ms> [step_ms]` keeps drawing while time passes, and `film-stop`
//! waits for the files and ends it. PNG encoding runs on worker threads behind
//! a short queue, so the script mostly pays for the read-back.

use std::cell::RefCell;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, AsyncApp, Window};

/// Frames waiting for the encoder; each is a full window read-back.
const QUEUE: usize = 8;
const ENCODERS: usize = 2;

struct Film {
    prefix: String,
    next: usize,
    /// The last frame sent, so a frame that did not change is not saved again.
    last: Option<image::RgbaImage>,
    tx: SyncSender<(String, image::RgbaImage)>,
    workers: Vec<JoinHandle<Result<(), String>>>,
}

thread_local! {
    static FILM: RefCell<Option<Film>> = const { RefCell::new(None) };
}

pub(super) fn start(prefix: &str) -> Result<String, String> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err("film needs <prefix>".into());
    }
    FILM.with(|f| {
        let mut f = f.borrow_mut();
        if let Some(on) = f.as_ref() {
            return Err(format!("film {} is still running", on.prefix));
        }
        let (tx, rx) = sync_channel::<(String, image::RgbaImage)>(QUEUE);
        let rx = Arc::new(Mutex::new(rx));
        let workers = (0..ENCODERS)
            .map(|_| {
                let rx = Arc::clone(&rx);
                std::thread::spawn(move || {
                    let mut first_error = None;
                    loop {
                        let job = rx.lock().map_err(|_| "film queue poisoned".to_string())?.recv();
                        let Ok((path, img)) = job else { break };
                        if let Err(err) = img.save(&path)
                            && first_error.is_none()
                        {
                            first_error = Some(format!("save {path}: {err}"));
                        }
                    }
                    first_error.map_or(Ok(()), Err)
                })
            })
            .collect();
        *f = Some(Film { prefix: prefix.to_string(), next: 0, last: None, tx, workers });
        Ok(format!("film {prefix}"))
    })
}

pub(super) fn stop() -> Result<String, String> {
    let Some(film) = FILM.with(|f| f.borrow_mut().take()) else {
        return Err("film is not running".into());
    };
    let Film { prefix, next, tx, workers, .. } = film;
    drop(tx);
    for worker in workers {
        worker.join().map_err(|_| "film encoder panicked".to_string())??;
    }
    Ok(format!("film {prefix} frames={next}"))
}

/// Saves the frame just drawn when film mode is on and it differs from the last one.
pub(super) fn after_draw(window: &Window) {
    FILM.with(|f| {
        let mut f = f.borrow_mut();
        let Some(film) = f.as_mut() else { return };
        match window.render_to_image() {
            Ok(img) => {
                if film.last.as_ref() == Some(&img) {
                    return;
                }
                film.last = Some(img.clone());
                let path = format!("{}{:03}.png", film.prefix, film.next);
                if film.tx.send((path, img)).is_ok() {
                    film.next += 1;
                }
            }
            Err(err) => crate::log(&format!("film: render_to_image failed: {err}")),
        }
    });
}

/// `film-hold <ms> [step_ms]`: draws every `step_ms` (16) for `ms`, so an
/// animation started by the previous step is filmed as it plays.
pub(super) async fn hold(any: AnyWindowHandle, arg: &str, cx: &mut AsyncApp) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let ms: u64 = parts.next().and_then(|s| s.parse().ok()).ok_or("film-hold needs <ms> [step_ms]")?;
    let step: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16).max(1);
    let end = Instant::now() + Duration::from_millis(ms);
    let mut drawn = 0;
    while Instant::now() < end {
        cx.background_executor().timer(Duration::from_millis(step)).await;
        cx.update(|cx| super::draw(any, cx));
        drawn += 1;
    }
    Ok(format!("film-hold {ms}ms draws={drawn}"))
}
