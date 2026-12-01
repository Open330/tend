//! Files a task agent's ended turn as its task's result
//! ([`tend::turn_result`]).

use tend::dashboard::work_store::SharedWorkStore;
use tend::review::ReviewStore;
use tokio::sync::broadcast;

pub(super) fn spawn_turn_result_task(
    store: tend::SharedStore,
    reviews: ReviewStore,
    works: SharedWorkStore,
    shutdown_tx: &broadcast::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    let mut shutdown = shutdown_tx.subscribe();
    let mut transitions = store.subscribe();
    tokio::spawn(async move {
        loop {
            let transition = tokio::select! {
                _ = shutdown.recv() => break,
                received = transitions.recv() => match received {
                    Ok(transition) => transition,
                    // A dropped Working → Idle is a turn not filed; the next
                    // turn files its own.
                    Err(broadcast::error::RecvError::Lagged(dropped)) => {
                        tracing::debug!(dropped, "turn result transition stream lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            if let Some(agent) = tend::turn_result::started_turn(&transition).cloned() {
                // In order with the stream: a new turn withdraws the open
                // result before any later turn's result can be filed.
                tend::turn_result::new_turn(&store, &reviews, &agent).await;
                continue;
            }
            let Some(agent) = tend::turn_result::ended_turn(&transition).cloned() else {
                continue;
            };
            let (store, reviews, works) = (store.clone(), reviews.clone(), works.clone());
            // Declared checks can take minutes: never hold up the next turn.
            tokio::spawn(async move {
                tend::turn_result::file(&store, &reviews, &works, &agent).await;
            });
        }
    })
}
