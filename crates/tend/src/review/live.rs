//! What [`super::ReviewStore`] keeps beside its connection, under the same
//! lock: the queue's first page, so a poll that finds nothing changed
//! decodes nothing.

use super::{ReviewError, ReviewItem, ReviewPage, ReviewQuery};
use rusqlite::{params, Connection};

/// Stored bytes decoded for the page held. A larger page is read from the
/// database each time.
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
    page: ReviewPage,
}

impl HeldPage {
    /// The page of `limit` items, when this one was read that far or holds
    /// the whole queue. Copies only the items it returns.
    fn first(&self, limit: usize) -> Option<ReviewPage> {
        if self.limit < limit && self.page.has_more {
            return None;
        }
        let items = &self.page.items;
        Some(ReviewPage {
            items: items[..items.len().min(limit)].to_vec(),
            has_more: items.len() > limit || self.page.has_more,
        })
    }
}

/// Open items, oldest first, from the start: the pages the decision queue
/// polls. All of them are prefixes of one order, so one page answers every
/// size up to its own, and any size once it holds the whole queue.
#[derive(Default)]
pub(super) struct QueuePages {
    /// When `held` was read.
    stamp: Option<Stamp>,
    held: Option<HeldPage>,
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
            self.held = None;
            self.stamp = Some(stamp);
        }
        if let Some(page) = self.held.as_ref().and_then(|held| held.first(query.limit)) {
            return Ok(page);
        }
        #[cfg(test)]
        {
            self.loads += 1;
        }
        let (page, bytes) = read_page(connection, query)?;
        // Read because the held page is shorter, so this one replaces it. One
        // too large to hold leaves the shorter one answering its own sizes.
        if bytes <= MAX_BYTES {
            self.held = Some(HeldPage {
                limit: query.limit,
                page: page.clone(),
            });
        }
        Ok(page)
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
        // Another size is cut from it, with its own `has_more`.
        let short = store.list(queue(1)).await.unwrap();
        assert_eq!((&*short.items[0].id, short.items.len()), (&*a, 1));
        assert!(short.has_more);
        assert_eq!(loads(&store), 1);

        // This connection's own write is seen at once.
        store
            .dispose(a, DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        assert_eq!(ids(&store, queue(10)).await, [b]);
        assert_eq!(loads(&store), 2);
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
        assert!(inspect(&store, |queue| queue.held.is_none()));

        // Nor does a held page, though it is the whole queue, answer them.
        let id = store.create(claim("b", None)).await.unwrap().id;
        store.list(queue(10)).await.unwrap();
        let newest = ReviewQuery {
            oldest_first: false,
            ..queue(1)
        };
        assert_eq!(ids(&store, newest).await, std::slice::from_ref(&id));
        let second = ReviewQuery {
            offset: 1,
            ..queue(10)
        };
        assert_eq!(ids(&store, second).await, [id]);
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
        assert!(inspect(&store, |queue| queue.held.is_none()));
        store
            .with(|db| {
                db.execute("UPDATE review_items SET body = substr(body, 2)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(ids(&store, queue(10)).await.len(), 1);
    }

    /// `count` open items, in one transaction. They share timestamps in
    /// pairs, so `rowid` decides part of the order.
    async fn seed(store: &ReviewStore, count: u32) {
        let first = store.create(claim("seed", None)).await.unwrap();
        store
            .with(move |db| {
                let tx = db.transaction()?;
                for n in 1..count {
                    let mut item = first.clone();
                    item.id = format!("{}-{n}", first.id);
                    item.summary = format!("item {n}");
                    tx.execute(
                        "INSERT INTO review_items
                           (id, target_key, generation, requested_at_ns, body)
                         SELECT ?1, target_key, ?2 + 1, requested_at_ns + ?2 / 2, ?3
                         FROM review_items WHERE id = ?4",
                        params![item.id, n, serde_json::to_string(&item)?, first.id],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Poll each size: every page is exactly what the database answers.
    /// Returns the pages decoded to serve them.
    async fn poll(store: &ReviewStore, limits: &[usize]) -> usize {
        let before = loads(store);
        for &limit in limits {
            let page = store.list(queue(limit)).await.unwrap();
            let stored = store
                .with(move |db| read_page(db, queue(limit)))
                .await
                .unwrap()
                .0;
            assert!(page == stored, "the page of {limit} differs");
        }
        loads(store) - before
    }

    #[tokio::test]
    async fn mixed_page_sizes_share_one_load() {
        // Open items, and the loads when the smallest size comes first: one
        // more only after a truncated page. Largest first is always one.
        for (open, growing) in [
            (1, 1),
            (99, 1),
            (100, 1),
            (101, 2),
            (200, 2),
            (201, 2),
            (202, 3),
            (500, 3),
            (501, 3),
        ] {
            for (limits, budget) in [([100, 201, 500], growing), ([500, 201, 100], 1)] {
                let store = ReviewStore::in_memory();
                seed(&store, open).await;
                assert_eq!(poll(&store, &limits).await, budget, "{open} open");
                // Whatever the order, an unchanged queue is not read again.
                let again = poll(&store, &[201, 100, 500]).await;
                assert_eq!(again, 0, "{open} open");
            }
        }
    }

    #[tokio::test]
    async fn a_commit_invalidates_every_page_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        let other = ReviewStore::open(&path).unwrap();
        seed(&store, 502).await;
        assert_eq!(poll(&store, &[500, 201, 100]).await, 1);

        // Whichever connection decides the oldest item, every size moves on
        // by one, and the smallest poll is the first to see it.
        for (writer, more) in [(&store, true), (&other, false)] {
            let oldest = ids(&store, queue(1)).await.remove(0);
            writer
                .dispose(oldest.clone(), DispositionKind::Accepted, user(), None)
                .await
                .unwrap();
            assert_eq!(poll(&store, &[100, 201, 500]).await, 3);
            assert_eq!(poll(&store, &[100, 201, 500]).await, 0);
            for limit in [100, 201, 500] {
                let page = store.list(queue(limit)).await.unwrap();
                assert_eq!(page.items.len(), limit);
                assert!(page.items.iter().all(|item| item.id != oldest));
                assert_eq!(page.has_more, limit < 500 || more);
            }
        }

        // A filing after the last item held still moves `has_more`.
        other.create(claim("late", None)).await.unwrap();
        assert!(store.list(queue(500)).await.unwrap().has_more);
        assert_eq!(poll(&store, &[500, 201, 100]).await, 0);
    }

    #[tokio::test]
    async fn only_the_largest_page_is_held() {
        let store = ReviewStore::in_memory();
        seed(&store, 10).await;
        for limit in [1, 3, 2, 6, 4] {
            store.list(queue(limit)).await.unwrap();
        }
        assert_eq!(loads(&store), 3);
        let held = inspect(&store, |queue| {
            let held = queue.held.as_ref().unwrap();
            (held.limit, held.page.items.len())
        });
        assert_eq!(held, (6, 6));
    }

    #[tokio::test]
    async fn the_held_page_is_bounded_by_bytes() {
        let store = ReviewStore::in_memory();
        seed(&store, 3).await;
        // Trailing spaces decode to the same item: bring the three bodies to
        // exactly the bound.
        store
            .with(|db| {
                let stored: i64 = db.query_row(
                    "SELECT SUM(LENGTH(CAST(body AS BLOB))) FROM review_items",
                    [],
                    |row| row.get(0),
                )?;
                let stored = usize::try_from(stored).unwrap();
                db.execute(
                    "UPDATE review_items SET body = body || ?1
                     WHERE rowid = (SELECT MAX(rowid) FROM review_items)",
                    [" ".repeat(MAX_BYTES - stored)],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(poll(&store, &[10, 10, 1]).await, 1);

        store
            .with(|db| {
                db.execute(
                    "UPDATE review_items SET body = body || ' '
                     WHERE rowid = (SELECT MAX(rowid) FROM review_items)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        // One byte over is read each time, and leaves the shorter page held.
        assert_eq!(poll(&store, &[1]).await, 1);
        assert_eq!(poll(&store, &[10, 10]).await, 2);
        let held = inspect(&store, |queue| queue.held.as_ref().unwrap().limit);
        assert_eq!(held, 1);
        assert_eq!(poll(&store, &[1]).await, 0);
    }

    #[tokio::test]
    async fn a_failed_larger_page_leaves_the_shorter_one_answering() {
        let store = ReviewStore::in_memory();
        seed(&store, 5).await;
        store
            .with(|db| {
                db.execute(
                    "UPDATE review_items SET body = '{' || body
                     WHERE rowid = (SELECT MAX(rowid) FROM review_items)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(poll(&store, &[2]).await, 1);
        // The item after a page's last is decoded too, for `has_more`.
        assert!(store.list(queue(4)).await.is_err());
        assert!(store.list(queue(5)).await.is_err());
        assert_eq!(loads(&store), 3);
        assert_eq!(poll(&store, &[2, 1]).await, 0);
    }
}
