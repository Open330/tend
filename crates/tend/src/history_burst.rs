//! Share one fixed, already device-filtered history read per owner.
//! Never store a board, a device identity, or an operator's response.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

struct Read<T> {
    started: Instant,
    value: OnceCell<T>,
}

/// One slot per controller or relay connection. A change detaches any
/// in-flight read, so its result cannot repopulate the slot after the change.
pub struct HistoryBurst<T>(Mutex<Option<Arc<Read<T>>>>);

impl<T> Default for HistoryBurst<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T> HistoryBurst<T> {
    pub fn invalidate(&self) {
        self.0.lock().unwrap().take();
    }

    /// A zero window only shares overlapping requests. Failed reads are
    /// retried by the next caller, including when a leader is cancelled.
    pub async fn read<E>(
        &self,
        window: Duration,
        load: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, E>
    where
        T: Clone,
    {
        let read = {
            let mut slot = self.0.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|r| r.value.initialized() && r.started.elapsed() >= window)
            {
                slot.take();
            }
            Arc::clone(slot.get_or_insert_with(|| {
                Arc::new(Read {
                    started: Instant::now(),
                    value: OnceCell::new(),
                })
            }))
        };
        let result = read.value.get_or_try_init(|| load).await.cloned();
        if window.is_zero() && result.is_ok() {
            // The last dashboard request can be the last for a long time.
            // Drop the potentially large cross-host page with its readers.
            let mut slot = self.0.lock().unwrap();
            if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, &read)) {
                slot.take();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn overlapping_home_reads_share_but_later_reads_refresh() {
        let slot = HistoryBurst::default();
        let first = slot.read(Duration::ZERO, async {
            tokio::task::yield_now().await;
            Ok::<_, ()>(1)
        });
        let next = slot.read(Duration::ZERO, async { Ok::<_, ()>(2) });
        let (a, b) = tokio::join!(biased; first, next);
        assert_eq!((a, b), (Ok(1), Ok(1)));
        assert_eq!(
            slot.read(Duration::ZERO, async { Ok::<_, ()>(3) }).await,
            Ok(3)
        );
    }

    #[tokio::test]
    async fn relay_reuses_only_successful_reads_until_invalidated() {
        let slot = HistoryBurst::default();
        let read = |value| slot.read(Duration::from_secs(1), std::future::ready(value));
        assert_eq!(read(Err(0)).await, Err(0));
        assert_eq!(read(Ok(1)).await, Ok(1));
        assert_eq!(read(Ok(2)).await, Ok(1));
        assert_eq!(read(Ok(3)).await, Ok(1));
        slot.invalidate();
        assert_eq!(read(Ok(4)).await, Ok(4));
        slot.invalidate();
        let old = slot.read(Duration::ZERO, async {
            slot.invalidate();
            Ok::<_, ()>(5)
        });
        assert_eq!(old.await, Ok(5));
        assert_eq!(read(Ok(6)).await, Ok(6));
    }
}
