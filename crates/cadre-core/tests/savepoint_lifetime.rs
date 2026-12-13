use std::panic::Location;

use cadre_core::TxTracker;

#[test]
fn stale_savepoint_guard_preserves_current_transaction_savepoint() {
    let tracker = TxTracker::new();
    let first_tx = tracker.enter(Location::caller()).unwrap();
    let stale_savepoint = tracker.enter_savepoint();
    drop(first_tx);
    assert_eq!(tracker.active_tx_id(), None);
    assert!(!tracker.in_savepoint());

    let current_tx = tracker.enter(Location::caller()).unwrap();
    let current_savepoint = tracker.enter_savepoint();
    assert_eq!(tracker.active_tx_id(), Some(current_tx.tx_id()));
    assert!(tracker.in_savepoint());

    drop(stale_savepoint);
    assert_eq!(tracker.active_tx_id(), Some(current_tx.tx_id()));
    assert!(tracker.in_savepoint());

    drop(current_savepoint);
    assert_eq!(tracker.active_tx_id(), Some(current_tx.tx_id()));
    assert!(!tracker.in_savepoint());
}

#[test]
fn nested_savepoint_guards_release_one_level_each() {
    let tracker = TxTracker::new();
    let tx = tracker.enter(Location::caller()).unwrap();
    let outer_savepoint = tracker.enter_savepoint();
    let inner_savepoint = tracker.enter_savepoint();
    assert_eq!(tracker.active_tx_id(), Some(tx.tx_id()));
    assert!(tracker.in_savepoint());

    drop(inner_savepoint);
    assert_eq!(tracker.active_tx_id(), Some(tx.tx_id()));
    assert!(tracker.in_savepoint());

    drop(outer_savepoint);
    assert_eq!(tracker.active_tx_id(), Some(tx.tx_id()));
    assert!(!tracker.in_savepoint());
}
