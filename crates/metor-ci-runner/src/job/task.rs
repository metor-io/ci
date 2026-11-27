//! Task drivers: own one [`TaskHandle`], forward stop signals, and report the exit.

use tokio::sync::mpsc;

use crate::error::ExecError;
use crate::executor::{ExitOutcome, StopSignal, TaskHandle};

/// Waits for the task, delivering signals sent on `signals` meanwhile.
pub(crate) async fn drive<T: TaskHandle>(
    mut handle: T,
    mut signals: mpsc::UnboundedReceiver<StopSignal>,
) -> Result<ExitOutcome, ExecError> {
    let mut open = true;
    loop {
        tokio::select! {
            res = handle.wait() => return res,
            sig = signals.recv(), if open => match sig {
                Some(sig) => {
                    if let Err(e) = handle.signal(sig).await {
                        tracing::warn!(error = %e, ?sig, "signalling task failed");
                    }
                }
                None => open = false,
            },
        }
    }
}
