//! The supervisor (plan 05 §2, §7.5): one actor per claimed job; exits once drained.

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::acquire::Claimed;
use crate::api::ControlPlane;
use crate::executor::Executor;
use crate::job::{JobCtx, run_job};
use crate::own_jobs::Router;

/// Runs actors for claimed jobs. Returns once `claimed` is closed (the acquirer stopped) and
/// every actor has finished.
pub(crate) async fn run<E: Executor, C: ControlPlane>(
    ctx: JobCtx<E, C>,
    mut claimed: mpsc::Receiver<Claimed>,
    router: Router,
    drain: CancellationToken,
) {
    let mut actors = JoinSet::new();
    let mut open = true;
    let mut draining = false;
    while open || !actors.is_empty() {
        tokio::select! {
            c = claimed.recv(), if open => match c {
                Some(Claimed { job, events, permit }) => {
                    let (ctx, router) = (ctx.clone(), router.clone());
                    actors.spawn(async move {
                        let id = job.id;
                        run_job(ctx, job, events).await;
                        router.remove(id);
                        drop(permit);
                    });
                }
                None => open = false,
            },
            Some(res) = actors.join_next(), if !actors.is_empty() => {
                if let Err(e) = res {
                    tracing::error!(error = %e, "job actor panicked");
                }
            }
            _ = drain.cancelled(), if !draining => {
                draining = true;
                tracing::info!("draining {} jobs (send again to abort)", actors.len());
            }
        }
    }
}
