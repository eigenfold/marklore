//! The gate's background runs, using its active data folder and MCP setup.

use std::{
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    task::{Poll, Waker},
    time::Duration,
};

use gpui::{App, BackgroundExecutor, Task};
use marklore_ai::{
    claude_cli,
    runs::{RUN_TIMEOUT, Runs},
    store::{Result, Store},
};
use marklore_core::i18n::t;
#[cfg(feature = "shot")]
use serde_json::Value;

static ENGINE: OnceLock<Option<Runs>> = OnceLock::new();
type Notify = dyn Fn() + Send + Sync;
static NOTIFY: Mutex<Option<Arc<Notify>>> = Mutex::new(None);

#[derive(Default)]
struct SignalState {
    pending: bool,
    waker: Option<Waker>,
    closed: bool,
}

/// Pure-std cross-thread wakeup signal for worker-to-UI refresh notifications.
#[derive(Clone, Default)]
pub(crate) struct Signal(Arc<Mutex<SignalState>>);

impl Signal {
    pub(crate) fn wake(&self) {
        let waker = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            state.pending = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn close(&self) {
        let waker = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) async fn next(&self) -> bool {
        std::future::poll_fn(|cx| {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if std::mem::take(&mut state.pending) {
                return Poll::Ready(true);
            }
            if state.closed {
                return Poll::Ready(false);
            }
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

fn engine(scripted: bool) -> Result<&'static Runs> {
    ENGINE.get_or_init(|| {
        let setup = crate::ai_settings::setup()?;
        let session = crate::session::session_path();
        let timeout = if scripted {
            std::env::var("MARKLORE_TEST_RUN_TIMEOUT_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&ms| ms > 0)
                .map(Duration::from_millis)
                .unwrap_or(RUN_TIMEOUT)
        } else {
            RUN_TIMEOUT
        };
        let runs = Runs::new(
            Store::beside_session(&session),
            setup,
            Path::new(&crate::ai_settings::plain(session.parent()?)).to_owned(),
            move || {
                if scripted {
                    // Scripts have an explicit fixture input and never search
                    // installed copies, even if FOLIO_CLAUDE is set.
                    let fixture = std::env::var_os("MARKLORE_TEST_CLAUDE")?;
                    let path = std::env::var_os("PATH")
                        .or_else(|| std::env::var_os("Path"))
                        .unwrap_or_default();
                    claude_cli::override_command(Path::new(&fixture), &path)
                } else {
                    claude_cli::from_env()
                }
            },
            || {
                let notify = NOTIFY.lock().unwrap().clone();
                if let Some(notify) = notify {
                    notify();
                }
            },
            timeout,
        );
        if let Err(error) = runs.recover() {
            crate::log(&format!("ai run recovery: {error}"));
        }
        Some(runs)
    }).as_ref().ok_or_else(|| t("后台 AI 没能启动：找不到 Marklore 的程序或数据目录").into())
}

/// Register the panel's change callback. It is invoked on a worker thread.
pub(crate) fn set_notify(notify: impl Fn() + Send + Sync + 'static) {
    *NOTIFY.lock().unwrap() = Some(Arc::new(notify));
}

pub(crate) fn recover(cx: &App) {
    let scripted = crate::appshell::scripted();
    cx.background_executor().spawn(async move {
        if let Err(error) = engine(scripted) {
            crate::log(&format!("ai runs: {error}"));
        }
    }).detach();
}

pub(crate) fn close(cx: &App) -> Task<()> {
    cx.background_executor().spawn(async {
        if let Some(Some(runs)) = ENGINE.get() {
            runs.close();
        }
    })
}

pub(crate) fn start(executor: &BackgroundExecutor) -> Task<Result<String>> {
    let scripted = crate::appshell::scripted();
    executor.spawn(async move { engine(scripted)?.start() })
}

pub(crate) fn stop(executor: &BackgroundExecutor, id: String) -> Task<Result<()>> {
    let scripted = crate::appshell::scripted();
    executor.spawn(async move { engine(scripted)?.stop(&id) })
}

pub(crate) fn dismiss(executor: &BackgroundExecutor, id: String) -> Task<Result<()>> {
    let scripted = crate::appshell::scripted();
    executor.spawn(async move {
        engine(scripted)?.dismiss(&id);
        Ok(())
    })
}

#[cfg(feature = "shot")]
pub(crate) fn state(executor: &BackgroundExecutor) -> Task<Result<Vec<Value>>> {
    let scripted = crate::appshell::scripted();
    executor.spawn(async move { engine(scripted)?.list() })
}

#[cfg(test)]
mod tests {
    use super::Signal;
    use std::future::Future;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::{self, Thread};

    struct ThreadWake(Thread);

    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn block_on<T>(fut: impl Future<Output = T>) -> T {
        let mut fut = pin!(fut);
        let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(val) => return val,
                Poll::Pending => thread::park(),
            }
        }
    }

    #[test]
    fn signal_wakes_across_threads_coalesces_and_closes() {
        let sig = Signal::default();
        sig.wake();
        sig.wake();
        assert!(block_on(sig.next()));

        let sig_bg = sig.clone();
        let handle = thread::spawn(move || {
            sig_bg.wake();
        });
        assert!(block_on(sig.next()));
        handle.join().unwrap();

        let sig_close = sig.clone();
        let handle = thread::spawn(move || {
            sig_close.close();
        });
        assert!(!block_on(sig.next()));
        handle.join().unwrap();

        sig.wake();
        assert!(!block_on(sig.next()));
    }
}
