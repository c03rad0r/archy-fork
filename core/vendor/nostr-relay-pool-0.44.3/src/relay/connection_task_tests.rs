// Authored source tests only: UNRUN. No sockets, signer, database or network.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::oneshot;

fn owned() -> ConnectionTask {
    let owner = ConnectionTask::default();
    assert!(owner.enable());
    owner
}

#[tokio::test]
async fn unowned_mode_cannot_claim_a_join() {
    let owner = ConnectionTask::default();
    assert!(owner.close_and_join().await.is_err());
}

#[tokio::test]
async fn cannot_enable_after_unowned_spawn() {
    let owner = ConnectionTask::default();
    assert!(owner.spawn(async {}));
    assert!(!owner.enable());
    assert!(owner.close_and_join().await.is_err());
}

struct Dropped(Arc<AtomicBool>);
impl Drop for Dropped {
    fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
}

#[tokio::test]
async fn join_waits_for_actual_future_destruction() {
    let owner = owned();
    let dropped = Arc::new(AtomicBool::new(false));
    let witness = Dropped(dropped.clone());
    let (tx, rx) = oneshot::channel::<()>();
    assert!(owner.spawn(async move { let _witness = witness; let _ = rx.await; }));
    let mut join = Box::pin(owner.close_and_join());
    std::future::poll_fn(|cx| {
        assert!(join.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    assert!(!dropped.load(Ordering::SeqCst));
    tx.send(()).unwrap();
    join.await.unwrap();
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancelled_join_keeps_handle_for_retry() {
    let owner = owned();
    let (tx, rx) = oneshot::channel::<()>();
    assert!(owner.spawn(async move { let _ = rx.await; }));
    let mut join = Box::pin(owner.close_and_join());
    std::future::poll_fn(|cx| {
        assert!(join.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    drop(join);
    assert!(owner.state.lock().unwrap().handle.is_some());
    assert!(!owner.spawn(async {}));
    tx.send(()).unwrap();
    owner.close_and_join().await.unwrap();
    assert!(owner.state.lock().unwrap().handle.is_none());
}

#[tokio::test]
async fn pending_task_cannot_be_overwritten() {
    let owner = owned();
    let (tx, rx) = oneshot::channel::<()>();
    assert!(owner.spawn(async move { let _ = rx.await; }));
    assert!(!owner.spawn(async {}));
    tx.send(()).unwrap();
    owner.close_and_join().await.unwrap();
}

#[tokio::test]
async fn panic_is_sticky_after_join_and_refuses_replacement() {
    let owner = owned();
    assert!(owner.spawn(async { panic!("intentional join failure"); }));
    assert!(owner.close_and_join().await.is_err());
    assert!(owner.close_and_join().await.is_err());
    assert!(!owner.spawn(async {}));
}

#[tokio::test]
async fn closing_empty_owner_permanently_refuses_spawn() {
    let owner = owned();
    owner.close_and_join().await.unwrap();
    assert!(!owner.spawn(async {}));
}
