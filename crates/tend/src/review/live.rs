//! What [`super::ReviewStore`] keeps beside its connection, under the same
//! lock: the queue's first pages, so a poll that finds nothing changed
//! decodes nothing.

use super::{ReviewError, ReviewItem, ReviewPage, ReviewQuery};
use rusqlite::{params, Connection};

/// Distinct page sizes held at once.
const MAX_PAGES: usize = 4;
/// Stored bytes of the items held, over every page. A larger page is read
/// from the database each time.
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// The connection and what was read through it.
pub(super) struct Locked {
    pub(super) connection: Connection,
    pub(super) queue: QueuePages,
}

impl Locked {
    pub(super) fn new(connection: Connection) -> Self {
        Self {
            connection,
            queue: QueuePages::default(),
        }
    }
}

/// The database as one connection sees it: `data_version` moves on another
/// connection's commit, `total_changes` on this connection's own writes.
/// Neither covers the other, and both mean something only on the connection
/// they were read from.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    data_version: i64,
    total_changes: u64,
}

impl Stamp {
    fn read(connection: &Connection) -> Result<Self, ReviewError> {
        Ok(Self {
            data_version: connection.pragma_query_value(None, "data_version", |row| row.get(0))?,
            total_changes: connection.total_changes(),
        })
    }
}

struct HeldPage {
    limit: usize,
    bytes: usize,
    page: ReviewPage,
}

/// Open items, oldest first, from the start: the pages the decision queue
/// polls. Everything held was read at `stamp`.
#[derive(Default)]
pub(super) struct QueuePages {
    stamp: Option<Stamp>,
    /// Oldest read first.
    pages: Vec<HeldPage>,
    /// Pages read and decoded from the database.
    #[cfg(test)]
    loads: usize,
}

impl QueuePages {
    pub(super) fn covers(query: ReviewQuery) -> bool {
        query.open_only && query.oldest_first && query.offset == 0
    }

    /// The page for a query this [`Self::covers`], its limit already clamped.
    pub(super) fn read(
        &mut self,
        connection: &Connection,
        query: ReviewQuery,
    ) -> Result<ReviewPage, ReviewError> {
        // Before the page: a commit landing between the two leaves a newer
        // page under an older stamp, which the next read drops. The other
        // order would keep an older page as current.
        let stamp = Stamp::read(connection)?;
        if self.stamp != Some(stamp) {
            self.pages.clear();
            self.stamp = Some(stamp);
        }
        if let Some(held) = self.pages.iter().find(|held| held.limit == query.limit) {
            return Ok(held.page.clone());
        }
        #[cfg(test)]
        {
            self.loads += 1;
        }
        let (page, bytes) = read_page(connection, query)?;
        if bytes <= MAX_BYTES {
            self.hold(HeldPage {
                limit: query.limit,
                bytes,
                page: page.clone(),
            });
        }
        Ok(page)
    }

    fn hold(&mut self, new: HeldPage) {
        while self.pages.len() >= MAX_PAGES
            || self.pages.iter().map(|held| held.bytes).sum::<usize>() + new.bytes > MAX_BYTES
        {
            if self.pages.is_empty() {
                return;
            }
            self.pages.remove(0);
        }
        self.pages.push(new);
    }
}

/// One page from the database, and the stored bytes decoded for it.
/// `query.limit` is already clamped.
pub(super) fn read_page(
    connection: &Connection,
    query: ReviewQuery,
) -> Result<(ReviewPage, usize), ReviewError> {
    let filter = if query.open_only {
        "WHERE disposed_at_ns IS NULL"
    } else {
        ""
    };
    let order = if query.oldest_first { "ASC" } else { "DESC" };
    let mut statement = connection.prepare(&format!(
        "SELECT body FROM review_items {filter}
         ORDER BY requested_at_ns {order}, rowid {order} LIMIT ?1 OFFSET ?2"
    ))?;
    let fetch = i64::try_from(query.limit + 1).unwrap_or(i64::MAX);
    let offset = i64::try_from(query.offset).unwrap_or(i64::MAX);
    let mut bytes = 0;
    let mut items = statement
        .query_map(params![fetch, offset], |row| row.get::<_, String>(0))?
        .map(|body| {
            let body = body?;
            bytes += body.len();
            Ok(serde_json::from_str(&body)?)
        })
        .collect::<Result<Vec<ReviewItem>, ReviewError>>()?;
    let has_more = items.len() > query.limit;
    items.truncate(query.limit);
    Ok((ReviewPage { items, has_more }, bytes))
}

#[cfg(test)]
mod tests {
    use super::super::{
        ActorKind, DispositionKind, NewReview, ReviewActor, ReviewStore, ReviewTarget,
    };
    use super::*;
    use std::time::Duration;

    fn claim(session: &str, key: Option<&str>) -> NewReview {
        NewReview {
            target: ReviewTarget::Session {
                provider: None,
                session_id: session.into(),
            },
            summary: "check the migration".into(),
            anchor: None,
            idempotency_key: key.map(Into::into),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        }
    }

    fn user() -> ReviewActor {
        ReviewActor {
            kind: ActorKind::User,
            label: None,
        }
    }

    fn queue(limit: usize) -> ReviewQuery {
        ReviewQuery {
            open_only: true,
            oldest_first: true,
            limit,
            offset: 0,
        }
    }

    async fn ids(store: &ReviewStore, query: ReviewQuery) -> Vec<String> {
        let page = store.list(query).await.unwrap();
        page.items.into_iter().map(|item| item.id).collect()
    }

    fn inspect<T>(store: &ReviewStore, read: impl FnOnce(&QueuePages) -> T) -> T {
        read(&store.inner.as_ref().unwrap().lock().unwrap().queue)
    }

    fn loads(store: &ReviewStore) -> usize {
        inspect(store, |queue| queue.loads)
    }

    #[tokio::test]
    async fn every_clone_wakes_on_a_write_and_none_on_a_read_or_replay() {
        let store = ReviewStore::in_memory();
        let mut wakes = store.clone().subscribe();
        let item = store.create(claim("a", Some("k"))).await.unwrap();
        // Already sent when the write returns.
        assert!(wakes.has_changed().unwrap());
        let first = *wakes.borrow_and_update();

        store.create(claim("a", Some("k"))).await.unwrap();
        store.list(queue(10)).await.unwrap();
        store.list(queue(10)).await.unwrap();
        store.get(item.id.clone()).await.unwrap();
        store.summary().await.unwrap();
        store.decided(10).await.unwrap();
        store.pending_work_closes().await.unwrap();
        store.card_key().await.unwrap();
        assert!(!wakes.has_changed().unwrap());

        store
            .clone()
            .dispose(item.id.clone(), DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        assert!(wakes.has_changed().unwrap());
        assert!(*wakes.borrow_and_update() > first);

        // A write no method above makes, through `with` itself.
        store
            .with(move |db| {
                db.execute(
                    "UPDATE review_items SET disposed_at_ns = 1 WHERE id = ?1",
                    [item.id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(wakes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn a_rolled_back_write_does_not_wake() {
        let store = ReviewStore::in_memory();
        store
            .with(|db| {
                // Fails after the item row is written.
                db.execute_batch(
                    "CREATE TRIGGER fail_events BEFORE INSERT ON review_events
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let wakes = store.subscribe();
        assert!(store.create(claim("a", None)).await.is_err());
        assert!(!wakes.has_changed().unwrap());
        assert!(ids(&store, queue(10)).await.is_empty());
    }

    #[tokio::test]
    async fn a_write_whose_caller_was_cancelled_still_wakes() {
        let store = ReviewStore::in_memory();
        let mut wakes = store.subscribe();
        // Hold the connection so the write cannot finish before its caller
        // is gone.
        let (held, holding) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .with(move |_| {
                        let _ = held.send(());
                        let _ = released.recv();
                        Ok(())
                    })
                    .await
            }
        });
        holding.await.unwrap();
        let create = store.create(claim("a", None));
        assert!(tokio::time::timeout(Duration::from_millis(50), create)
            .await
            .is_err());
        assert!(!wakes.has_changed().unwrap());
        release.send(()).unwrap();
        holder.await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(5), wakes.changed())
            .await
            .expect("the committed write wakes")
            .unwrap();
        assert_eq!(ids(&store, queue(10)).await.len(), 1);
    }

    #[tokio::test]
    async fn an_unchanged_queue_page_is_decoded_once() {
        let store = ReviewStore::in_memory();
        let a = store.create(claim("a", None)).await.unwrap().id;
        let b = store.create(claim("b", None)).await.unwrap().id;
        for _ in 0..3 {
            assert_eq!(ids(&store.clone(), queue(10)).await, [&*a, &*b]);
        }
        assert_eq!(loads(&store), 1);
        // Another size is its own page, with its own `has_more`.
        let short = store.list(queue(1)).await.unwrap();
        assert_eq!((short.items.len(), short.has_more), (1, true));
        assert_eq!(loads(&store), 2);

        // This connection's own write is seen at once.
        store
            .dispose(a, DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        assert_eq!(ids(&store, queue(10)).await, [b]);
        assert_eq!(loads(&store), 3);
    }

    #[tokio::test]
    async fn only_the_queues_first_page_is_held() {
        let store = ReviewStore::in_memory();
        store.create(claim("a", None)).await.unwrap();
        for query in [
            ReviewQuery {
                open_only: false,
                ..queue(10)
            },
            ReviewQuery {
                oldest_first: false,
                ..queue(10)
            },
            ReviewQuery {
                offset: 1,
                ..queue(10)
            },
        ] {
            store.list(query).await.unwrap();
        }
        assert_eq!(inspect(&store, |queue| queue.pages.len()), 0);
    }

    #[tokio::test]
    async fn another_connections_commit_is_seen_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        let other = ReviewStore::open(&path).unwrap();
        // An empty page is held too, and must not outlive the first filing.
        assert!(ids(&store, queue(10)).await.is_empty());
        assert!(ids(&store, queue(10)).await.is_empty());
        assert_eq!(loads(&store), 1);

        let id = other.create(claim("a", None)).await.unwrap().id;
        assert_eq!(ids(&store, queue(10)).await, std::slice::from_ref(&id));
        other
            .dispose(id, DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        assert!(ids(&store, queue(10)).await.is_empty());
        assert_eq!(loads(&store), 3);
    }

    #[tokio::test]
    async fn a_failed_read_is_not_held() {
        let store = ReviewStore::in_memory();
        store.create(claim("a", None)).await.unwrap();
        store
            .with(|db| {
                db.execute("UPDATE review_items SET body = '{' || body", [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store.list(queue(10)).await.is_err());
        assert!(store.list(queue(10)).await.is_err());
        assert_eq!(loads(&store), 2);
        assert_eq!(inspect(&store, |queue| queue.pages.len()), 0);
        store
            .with(|db| {
                db.execute("UPDATE review_items SET body = substr(body, 2)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(ids(&store, queue(10)).await.len(), 1);
    }

    #[tokio::test]
    async fn held_pages_are_bounded_by_count() {
        let store = ReviewStore::in_memory();
        for limit in 1..=MAX_PAGES + 2 {
            store.list(queue(limit)).await.unwrap();
        }
        let limits: Vec<usize> = inspect(&store, |queue| {
            queue.pages.iter().map(|held| held.limit).collect()
        });
        assert_eq!(limits, (3..=MAX_PAGES + 2).collect::<Vec<_>>());
    }

    #[test]
    fn held_pages_are_bounded_by_bytes() {
        let held = |limit, bytes| HeldPage {
            limit,
            bytes,
            page: ReviewPage::default(),
        };
        let mut queue = QueuePages::default();
        queue.hold(held(1, MAX_BYTES / 2));
        queue.hold(held(2, MAX_BYTES / 2));
        assert_eq!(queue.pages.len(), 2);
        queue.hold(held(3, MAX_BYTES));
        assert_eq!(queue.pages.len(), 1);
        assert_eq!(queue.pages[0].limit, 3);
        queue.hold(held(4, MAX_BYTES + 1));
        assert!(queue.pages.is_empty());
    }
}
