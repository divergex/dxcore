use std::thread;
use std::time::Duration;

use dxcore::queue::{
    RecvError, RecvTimeoutError, TryRecvError, TrySendError, mpmc, mpsc, spmc, spsc,
};

#[test]
fn zero_capacity_is_rejected_by_every_factory() {
    assert!(spsc::<u32>(0).is_err());
    assert!(mpsc::<u32>(0).is_err());
    assert!(spmc::<u32>(0).is_err());
    assert!(mpmc::<u32>(0).is_err());
}

#[test]
fn consuming_queue_preserves_order_and_removes_on_read() {
    let (tx, rx) = spsc(8).unwrap();
    for value in 0..5 {
        tx.send(value).unwrap();
    }

    assert_eq!(rx.try_recv(), Ok(0));
    assert_eq!(rx.drain(2), vec![1, 2]);
    assert_eq!(rx.drain(10), vec![3, 4]);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn full_queue_hands_the_value_back() {
    let (tx, rx) = spsc(2).unwrap();
    tx.try_send(1).unwrap();
    tx.try_send(2).unwrap();

    let error = tx.try_send(3).unwrap_err();
    assert!(matches!(error, TrySendError::Full(3)));
    assert_eq!(error.into_inner(), 3);

    assert_eq!(rx.recv(), Ok(1));
    tx.try_send(3).unwrap();
}

#[test]
fn consuming_queue_reports_closure_on_both_sides() {
    let (tx, rx) = spsc(4).unwrap();
    tx.send(7).unwrap();
    drop(tx);
    assert_eq!(rx.recv(), Ok(7));
    assert_eq!(rx.recv(), Err(RecvError::Closed));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Closed));

    let (tx, rx) = spsc(4).unwrap();
    drop(rx);
    assert_eq!(tx.send(9).unwrap_err().0, 9);
    assert!(matches!(tx.try_send(9), Err(TrySendError::Closed(9))));
}

#[test]
fn consuming_recv_timeout_expires() {
    let (_tx, rx) = spsc::<u32>(1).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_millis(20)),
        Err(RecvTimeoutError::Timeout)
    );
}

#[test]
fn many_producers_keep_per_producer_order_and_lose_nothing() {
    const PRODUCERS: usize = 4;
    const ITEMS: usize = 200;

    // Capacity far below the item count, so senders block on back-pressure.
    let (tx, rx) = mpsc(8).unwrap();
    let handles: Vec<_> = (0..PRODUCERS)
        .map(|producer| {
            let tx = tx.clone();
            thread::spawn(move || {
                for item in 0..ITEMS {
                    tx.send((producer, item)).unwrap();
                }
            })
        })
        .collect();
    drop(tx);

    let mut next = [0usize; PRODUCERS];
    let mut received = 0;
    while let Ok((producer, item)) = rx.recv() {
        assert_eq!(item, next[producer], "producer {producer} out of order");
        next[producer] += 1;
        received += 1;
    }
    for handle in handles {
        handle.join().unwrap();
    }

    assert_eq!(received, PRODUCERS * ITEMS);
}

#[test]
fn retained_read_does_not_remove_for_other_subscribers() {
    let (publisher, mut first) = spmc(8).unwrap();
    let mut second = first.clone();
    for value in 10..14 {
        publisher.publish(value);
    }

    assert_eq!(first.drain(10), vec![10, 11, 12, 13]);
    assert_eq!(second.drain(10), vec![10, 11, 12, 13]);
    assert_eq!(first.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn slow_subscriber_is_told_how_many_items_it_missed() {
    let (publisher, mut subscriber) = spmc(4).unwrap();
    for value in 0..10 {
        publisher.publish(value);
    }

    // Items 0..6 were overwritten; 6..10 are retained.
    assert_eq!(subscriber.try_recv(), Err(TryRecvError::Lagged(6)));
    assert_eq!(subscriber.drain(10), vec![6, 7, 8, 9]);
    assert_eq!(subscriber.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn drain_stops_before_a_lag_so_it_is_not_swallowed() {
    let (publisher, mut subscriber) = spmc(2).unwrap();
    for value in 0..5 {
        publisher.publish(value);
    }

    assert!(subscriber.drain(10).is_empty());
    assert_eq!(subscriber.try_recv(), Err(TryRecvError::Lagged(3)));
    assert_eq!(subscriber.drain(10), vec![3, 4]);
}

#[test]
fn publisher_is_never_blocked_by_a_stalled_subscriber() {
    let (publisher, _stalled) = spmc(2).unwrap();
    // Far more than the capacity, with nobody reading: must not block.
    for value in 0..1_000 {
        assert_eq!(publisher.publish(value), value as u64);
    }
}

#[test]
fn new_subscribers_can_start_now_or_at_the_oldest_retained_item() {
    let (publisher, mut from_start) = spmc(3).unwrap();
    for value in 0..5 {
        publisher.publish(value);
    }

    let mut from_now = publisher.subscribe();
    let mut resubscribed = from_start.resubscribe();
    publisher.publish(5);
    // Taken after the last publish: 3, 4, 5 are what the ring still holds.
    let mut from_oldest = publisher.subscribe_from_oldest();

    assert_eq!(from_now.drain(10), vec![5]);
    assert_eq!(resubscribed.drain(10), vec![5]);
    assert_eq!(from_oldest.drain(10), vec![3, 4, 5]);
    assert_eq!(from_start.try_recv(), Err(TryRecvError::Lagged(3)));
}

#[test]
fn retained_queue_closes_only_after_the_last_publisher_drops() {
    let (publisher, mut subscriber) = mpmc(4).unwrap();
    let other = publisher.clone();
    other.publish(1);
    drop(other);

    assert_eq!(subscriber.try_recv(), Ok(1));
    assert_eq!(subscriber.try_recv(), Err(TryRecvError::Empty));

    drop(publisher);
    assert_eq!(subscriber.try_recv(), Err(TryRecvError::Closed));
    assert_eq!(subscriber.recv(), Err(RecvError::Closed));
}

#[test]
fn retained_queue_delivers_buffered_items_before_reporting_closed() {
    let (publisher, mut subscriber) = spmc(4).unwrap();
    publisher.publish("a");
    publisher.publish("b");
    drop(publisher);

    assert_eq!(subscriber.recv(), Ok("a"));
    assert_eq!(subscriber.recv(), Ok("b"));
    assert_eq!(subscriber.recv(), Err(RecvError::Closed));
}

#[test]
fn blocking_recv_wakes_when_an_item_is_published() {
    let (publisher, mut subscriber) = spmc(4).unwrap();
    let reader = thread::spawn(move || subscriber.recv());

    thread::sleep(Duration::from_millis(30));
    publisher.publish(42);

    assert_eq!(reader.join().unwrap(), Ok(42));
}

#[test]
fn retained_recv_timeout_expires_then_still_works() {
    let (publisher, mut subscriber) = spmc(4).unwrap();
    assert_eq!(
        subscriber.recv_timeout(Duration::from_millis(20)),
        Err(RecvTimeoutError::Timeout)
    );

    publisher.publish(3);
    assert_eq!(subscriber.recv_timeout(Duration::from_millis(20)), Ok(3));
}

#[test]
fn many_publishers_reach_every_subscriber() {
    const PUBLISHERS: usize = 3;
    const ITEMS: usize = 100;

    // Capacity holds everything, so no subscriber can lag.
    let (publisher, mut first) = mpmc(PUBLISHERS * ITEMS).unwrap();
    let mut second = first.clone();
    let handles: Vec<_> = (0..PUBLISHERS)
        .map(|id| {
            let publisher = publisher.clone();
            thread::spawn(move || {
                for item in 0..ITEMS {
                    publisher.publish((id, item));
                }
            })
        })
        .collect();
    drop(publisher);
    for handle in handles {
        handle.join().unwrap();
    }

    let a = first.drain(usize::MAX);
    let b = second.drain(usize::MAX);
    assert_eq!(a.len(), PUBLISHERS * ITEMS);
    assert_eq!(a, b, "subscribers must observe the same order");
    for id in 0..PUBLISHERS {
        let own: Vec<_> = a
            .iter()
            .filter(|(p, _)| *p == id)
            .map(|(_, i)| *i)
            .collect();
        assert_eq!(own, (0..ITEMS).collect::<Vec<_>>());
    }
}
