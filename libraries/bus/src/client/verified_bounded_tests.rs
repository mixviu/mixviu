// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
use super::*;
use crate::native_client::{NodedClient, UnixConnectOutcome};
use crate::{BoundedDeliveryEvent, BusMessage};
use std::collections::BTreeSet;

// Unit-test bus and test-broker's normal bus dependency are separate crate
// instances. Build options locally rather than passing that dependency's type.
fn options(broker: &test_broker::Broker) -> crate::native_client::UnixConnectOptions {
    let mut options =
        crate::native_client::UnixConnectOptions::new(crate::native_client::BrokerAccount {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        });
    options.endpoint = Some(broker.endpoint.clone());
    options.require_native_session = true;
    options
}

async fn caller(broker: &test_broker::Broker) -> crate::native_client::VerifiedConnection {
    let UnixConnectOutcome::VerifiedUnix(caller) =
        NodedClient::connect_unix("probe", &broker.url, &options(broker), None)
            .await
            .unwrap()
    else {
        panic!("verified caller")
    };
    caller
}

#[tokio::test]
async fn native_saturation_counts_every_request_without_blocking_replies() {
    use crate::native_client::unix::VerifiedIncoming;
    let broker = test_broker::Broker::start();
    let options = ConnectionOptions {
        unix: Some(options(&broker)),
        capacity: Some(2),
        refuse_overflowed_requests: true,
        ..Default::default()
    };
    let connection = Connection::connect_with_options("target", &broker.url, &options)
        .await
        .unwrap();
    let mut incoming = connection.take_native_incoming().unwrap();
    let probe = caller(&broker).await;
    // Both broker handlers and the target reader have wire-order barriers:
    // probe's ping follows its sends, target's ping reply follows the deliveries.
    for id in 0..100 {
        let request = BusMessage::new()
            .with_header("to", "target")
            .with_header("command", "probe")
            .with_header("id", &id.to_string());
        probe.client().send_raw(&request).await.unwrap();
    }
    probe
        .client()
        .call("noded", "noded.ping", serde_json::Value::Null)
        .await
        .unwrap();
    connection
        .call("noded", "noded.ping", serde_json::Value::Null)
        .await
        .unwrap();
    let ConnectionIncoming::Unix(
        VerifiedIncoming::Bounded {
            commands,
            refusals,
            gap,
            lost,
        },
        _,
    ) = &mut incoming
    else {
        panic!("bounded")
    };
    assert_eq!(commands.len(), 2);
    assert_eq!(refusals.len(), 2);
    assert!(
        !gap.load(Ordering::Acquire),
        "lost requests must not invalidate old consumers"
    );
    assert_eq!(
        lost.snapshot(),
        crate::native_client::LostRequests {
            over_cap: 0,
            queue_full: 96
        }
    );
    let mut ids = BTreeSet::new();
    for _ in 0..2 {
        let command = commands.recv().await.unwrap();
        assert!(ids.insert(command.command().id.clone().unwrap()));
        assert_eq!(command.trusted_context().unwrap().unix_uid, unsafe {
            libc::geteuid()
        });
        assert_eq!(command.trusted_context().unwrap().unix_gid, unsafe {
            libc::getegid()
        });
    }
    for _ in 0..2 {
        let refused = refusals.recv().await.unwrap();
        assert_eq!(refused.delivery(), crate::native_client::Delivery::Refuse);
        assert_eq!(refused.trusted_context().unwrap().unix_uid, unsafe {
            libc::geteuid()
        });
        assert!(ids.insert(refused.command().id.clone().unwrap()));
    }
    assert!(matches!(
        incoming.recv().await,
        Some((
            BoundedIncomingEvent::Overflow { dropped: 96 },
            CallerContext::Anonymous,
            true,
            None
        ))
    ));
    for _ in 0..10 {
        probe
            .client()
            .send("target", "notice", serde_json::Value::Null)
            .await
            .unwrap();
    }
    probe
        .client()
        .call("noded", "noded.ping", serde_json::Value::Null)
        .await
        .unwrap();
    connection
        .call("noded", "noded.ping", serde_json::Value::Null)
        .await
        .unwrap();
    // The preceding loss notification already used the control turn: queued
    // work gets the next turn even though notices have raised another gap.
    assert!(matches!(
        incoming.recv().await,
        Some((BoundedIncomingEvent::Command(_), _, true, None))
    ));
    assert!(matches!(
        incoming.recv().await,
        Some((
            BoundedIncomingEvent::Overflow { dropped: 1 },
            CallerContext::Anonymous,
            true,
            None
        ))
    ));
    let ConnectionIncoming::Unix(
        VerifiedIncoming::Bounded {
            commands,
            refusals,
            gap,
            lost,
        },
        _,
    ) = &incoming
    else {
        panic!("bounded")
    };
    assert_eq!(commands.len(), 1);
    assert_eq!(refusals.len(), 0);
    assert!(!gap.load(Ordering::Acquire));
    assert_eq!(lost.snapshot(), Default::default());
    connection.close().await;
    probe.client().close().await;
}

#[tokio::test]
async fn bounded_hop_refuses_once_and_reports_only_actual_loss() {
    let (sender, mut receiver) = contextual::channel(2);
    let outgoing = SupervisorOutgoing::ContextualBounded(sender);
    let mut refused = BTreeSet::new();
    for id in 0..100 {
        let command = IncomingCommand {
            generation: 0,
            from: "probe".into(),
            command: "probe".into(),
            id: Some(id.to_string()),
            args: serde_json::Value::Null,
            body: String::new(),
            headers: Default::default(),
        };
        match outgoing.forward_contextual(
            BoundedIncomingEvent::Command(command),
            CallerContext::Anonymous,
            false,
        ) {
            ForwardOutcome::Sent => {}
            ForwardOutcome::Refused(command, cause) => {
                assert_eq!(cause, None, "the supervisor's own hop was full");
                assert!(refused.insert(command.id.unwrap()));
            }
            ForwardOutcome::Stopped => panic!("receiver alive"),
        }
    }
    assert_eq!(refused.len(), 98);
    let mut delivered = BTreeSet::new();
    for _ in 0..2 {
        let Some(BoundedDeliveryEvent::Command(delivery)) = receiver.recv().await else {
            panic!("command")
        };
        assert!(!refused.contains(delivery.command().id.as_ref().unwrap()));
        assert!(delivered.insert(delivery.command().id.clone().unwrap()));
    }
    assert_eq!(refused.len() + delivered.len(), 100);
    outgoing.forward_contextual(
        BoundedIncomingEvent::Overflow { dropped: 96 },
        CallerContext::Anonymous,
        true,
    );
    assert!(matches!(
        receiver.recv().await,
        Some(BoundedDeliveryEvent::Overflow { dropped: 96 })
    ));
    for _ in 0..4 {
        let notice = IncomingCommand {
            generation: 0,
            from: "broker".into(),
            command: "notice".into(),
            id: None,
            args: serde_json::Value::Null,
            body: String::new(),
            headers: Default::default(),
        };
        assert!(matches!(
            outgoing.forward_contextual(
                BoundedIncomingEvent::Command(notice),
                CallerContext::Anonymous,
                true
            ),
            ForwardOutcome::Sent
        ));
    }
    assert!(matches!(
        receiver.recv().await,
        Some(BoundedDeliveryEvent::Command(_))
    ));
    assert!(matches!(
        receiver.recv().await,
        Some(BoundedDeliveryEvent::Overflow { dropped: 2 })
    ));
    assert!(matches!(
        receiver.recv().await,
        Some(BoundedDeliveryEvent::Command(_))
    ));
}

fn queued(id: usize) -> IncomingCommand {
    IncomingCommand {
        generation: 0,
        from: "peer".into(),
        command: "work".into(),
        id: Some(id.to_string()),
        args: serde_json::Value::Null,
        body: String::new(),
        headers: Default::default(),
    }
}

#[tokio::test]
async fn connection_commands_progress_with_controls_replenished_on_every_poll() {
    use crate::native_client::unix::{VerifiedCommand, VerifiedIncoming};
    use crate::native_client::{Refusal, RefusalReason};
    use std::sync::atomic::AtomicBool;
    for (gaps, losses, refusals) in [
        (true, false, false),
        (false, false, true),
        (false, true, false),
        (true, true, true),
    ] {
        let (tx, commands) = mpsc::channel(4);
        let (rtx, rx) = mpsc::channel(2);
        let gap = Arc::new(AtomicBool::new(false));
        let lost = Arc::<crate::native_client::unix::LostState>::default();
        let mut lane = ConnectionIncoming::Unix(
            VerifiedIncoming::Bounded {
                commands,
                refusals: rx,
                gap: gap.clone(),
                lost: lost.clone(),
            },
            false,
        );
        for id in 0..4 {
            tx.try_send(VerifiedCommand::new(queued(id), None))
                .ok()
                .unwrap();
        }
        let mut delivered = 0;
        for _ in 0..8 {
            if gaps {
                gap.store(true, Ordering::Release);
            }
            if losses {
                lost.record(crate::native_client::unix::LostCause::QueueFull);
            }
            if refusals {
                while rtx.capacity() > 0 {
                    let refusal = VerifiedCommand::new(queued(99), None)
                        .refusal(Refusal {
                            reason: RefusalReason::QueueFull,
                            bytes: 0,
                            limit: 65_536,
                        })
                        .unwrap();
                    rtx.try_send(refusal).ok().unwrap();
                }
            }
            let event = futures_util::poll!(std::pin::pin!(lane.recv()));
            let std::task::Poll::Ready(Some((event, caller, _, refused))) = event else {
                panic!("queued work must be ready")
            };
            assert!(matches!(caller, CallerContext::Anonymous));
            if let BoundedIncomingEvent::Command(command) = event
                && refused.is_none()
            {
                assert_eq!(command.id.as_deref(), Some(delivered.to_string().as_str()));
                delivered += 1;
            }
            if delivered == 4 {
                break;
            }
        }
        assert_eq!(delivered, 4, "four queued commands within eight recv calls");
    }
}

#[tokio::test]
async fn refused_event_keeps_its_marker_and_caller() {
    use crate::native_client::unix::{VerifiedCommand, VerifiedIncoming};
    use crate::native_client::{Refusal, RefusalReason};
    use crate::native_session::{Assurance, BrokerPrincipal, HexBytes, PrincipalVersion};
    use std::sync::atomic::AtomicBool;
    let principal = BrokerPrincipal {
        version: PrincipalVersion::V1,
        assurance: Assurance::LocalUnix,
        owner_node: "node-a".into(),
        unix_uid: 1000,
        unix_gid: 1000,
        peer_pid: 42,
        broker_epoch: HexBytes([1; 16]),
        connection_id: HexBytes([2; 16]),
        session: None,
    };
    let mut event = queued(7);
    event.body = "payload".into();
    event.headers = BTreeMap::from([
        ("type".to_string(), "event".to_string()),
        ("extra".to_string(), "value".to_string()),
    ]);
    let refusal = Refusal {
        reason: RefusalReason::TooLarge,
        bytes: 70_000,
        limit: 65_536,
    };
    let (_commands_tx, commands) = mpsc::channel(1);
    let (refusals_tx, refusals) = mpsc::channel(1);
    refusals_tx
        .try_send(
            VerifiedCommand::new(event, Some(principal.clone()))
                .refusal(refusal)
                .unwrap(),
        )
        .ok()
        .unwrap();
    let mut lane = ConnectionIncoming::Unix(
        VerifiedIncoming::Bounded {
            commands,
            refusals,
            gap: Arc::new(AtomicBool::new(false)),
            lost: Arc::default(),
        },
        false,
    );
    let Some((BoundedIncomingEvent::Command(command), caller, true, Some(cause))) =
        lane.recv().await
    else {
        panic!("a refusal")
    };
    assert_eq!(cause, refusal);
    assert!(
        matches!(&caller, CallerContext::Local(p) if *p == principal),
        "the refusal keeps its caller"
    );
    // NodedClient::respond reads this marker to send no reply to an event.
    assert_eq!(
        command.headers,
        BTreeMap::from([("type".to_string(), "event".to_string())])
    );
    assert!(command.body.is_empty());
    assert!(command.args.is_null());
    assert_eq!(command.id.as_deref(), Some("7"));
}

#[tokio::test]
async fn consumer_commands_progress_with_overflow_replenished_on_every_poll() {
    let (sender, mut lane) = contextual::channel(4);
    for id in 0..4 {
        sender
            .try_send(SupervisedDelivery::legacy(queued(id)))
            .ok()
            .unwrap();
    }
    let mut delivered = 0;
    for _ in 0..8 {
        sender.record_overflow(1);
        let event = futures_util::poll!(std::pin::pin!(lane.recv()));
        let std::task::Poll::Ready(Some(event)) = event else {
            panic!("queued work must be ready")
        };
        if let BoundedDeliveryEvent::Command(delivery) = event {
            assert_eq!(
                delivery.command().id.as_deref(),
                Some(delivered.to_string().as_str())
            );
            delivered += 1;
        }
    }
    assert_eq!(delivered, 4);
    // Deferred losses survive the command turn, without double-counting.
    assert!(matches!(
        lane.recv().await,
        Some(BoundedDeliveryEvent::Overflow { dropped: 1 })
    ));
}

#[tokio::test]
async fn verified_bounded_reconnect_and_busy_use_real_broker() {
    let mut broker = test_broker::Broker::start();
    let client = SupervisedClient::connect_options("target", &broker.url)
        .verified_unix(options(&broker))
        .bounded_incoming_rpc(2)
        .connect()
        .await
        .unwrap();
    let mut incoming = client.deliveries_bounded().unwrap();
    assert!(client.deliveries().is_none());
    let mut previous = None;
    for generation in 1..=2 {
        let probe = caller(&broker).await;
        // Fill the consumer hop using serialized request/reply probes. A ping
        // on target's reader is an ordering barrier, not a timed sleep.
        for id in 0..2 {
            probe
                .client()
                .send_raw(
                    &BusMessage::new()
                        .with_header("to", "target")
                        .with_header("command", "probe")
                        .with_header("id", &format!("held-{id}")),
                )
                .await
                .unwrap();
        }
        probe
            .client()
            .call("noded", "noded.ping", serde_json::Value::Null)
            .await
            .unwrap();
        client
            .call("noded", "noded.ping", serde_json::Value::Null)
            .await
            .unwrap();
        // While waiting for the refusal the supervisor can finish filling its hop.
        let reply = probe
            .client()
            .call_with_headers_raw("target", "probe", &Default::default(), "")
            .await
            .unwrap();
        assert_eq!(reply.0, 10);
        assert_eq!(reply.2.as_deref(), Some("BUSY"));
        for _ in 0..2 {
            let Some(BoundedDeliveryEvent::Command(delivery)) = incoming.recv().await else {
                panic!("command")
            };
            let principal = delivery.principal().unwrap();
            assert!(delivery.protected_recipient());
            assert_eq!(principal.unix_uid, unsafe { libc::geteuid() });
            assert_eq!(principal.unix_gid, unsafe { libc::getegid() });
            if let Some(epoch) = &previous {
                assert_ne!(&principal.broker_epoch, epoch);
            }
            assert_eq!(delivery.command().generation, generation);
        }
        // Drop several notices at the supervisor hop and get one invalidation.
        // The deterministic hop test separately pins accumulation.
        if generation == 1 {
            probe
                .client()
                .send("target", "epoch", serde_json::Value::Null)
                .await
                .unwrap();
            let Some(BoundedDeliveryEvent::Command(delivery)) = incoming.recv().await else {
                panic!("epoch")
            };
            previous = Some(delivery.principal().unwrap().broker_epoch);
            probe.client().close().await;
            broker.bounce();
            tokio::time::timeout(Duration::from_secs(15), async {
                while client.connection_generation() < 2 || client.state() != ConnState::Connected {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        } else {
            probe.client().close().await;
        }
    }
    client.close().await;
}

#[tokio::test]
async fn invalid_combinations_and_bounded_tcp_fallback_fail_connect() {
    let broker = test_broker::Broker::start();
    for capacity in [0, 1025] {
        assert!(
            SupervisedClient::connect_options("bad", &broker.url)
                .verified_unix(options(&broker))
                .bounded_incoming_rpc(capacity)
                .connect()
                .await
                .is_err()
        );
        assert!(
            SupervisedClient::connect_options("bad", &broker.url)
                .bounded_incoming_rpc(capacity)
                .verified_unix(options(&broker))
                .connect()
                .await
                .is_err()
        );
    }
    assert!(
        SupervisedClient::connect_options("bad", &broker.url)
            .verified_unix(options(&broker))
            .bounded_incoming(2)
            .connect()
            .await
            .is_err()
    );
    let mut direct = options(&broker);
    direct.incoming_capacity = Some(2);
    assert!(
        SupervisedClient::connect_options("bad", &broker.url)
            .verified_unix(direct)
            .connect()
            .await
            .is_err()
    );
    let mut fallback = options(&broker);
    fallback.endpoint = Some(broker.endpoint.with_file_name("absent.sock"));
    fallback.require_native_session = false;
    fallback.allow_unverified_tcp_fallback = true;
    fallback.discover_by_ping = false;
    assert!(
        SupervisedClient::connect_options("bad", &broker.url)
            .verified_unix(fallback)
            .bounded_incoming_rpc(2)
            .connect()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn direct_connection_sees_each_lost_cause_and_keeps_accepted_commands() {
    use crate::native_client::{Delivery, LostRequests};
    let wait = std::time::Duration::from_secs(10);
    let broker = test_broker::Broker::start();
    let mut direct = options(&broker);
    direct.incoming_capacity = Some(2);
    let UnixConnectOutcome::VerifiedUnix(target) =
        NodedClient::connect_unix("target", &broker.url, &direct, None)
            .await
            .unwrap()
    else {
        panic!("verified target")
    };
    let probe = caller(&broker).await;
    let request = |id: usize, command: &str, body: &str| {
        BusMessage::new()
            .with_header("to", "target")
            .with_header("command", command)
            .with_header("id", &id.to_string())
            .with_body(body)
    };

    // An over-cap drop queues nothing, so only the counts can tell the owner.
    let mut receiving = std::pin::pin!(target.recv_shared());
    let mut changing = std::pin::pin!(target.lost_changed(LostRequests::default()));
    tokio::select! {
        biased;
        _ = &mut receiving => panic!("nothing was sent"),
        _ = &mut changing => panic!("nothing was lost"),
        () = std::future::ready(()) => {}
    }
    let over_cap = request(0, &"c".repeat(129), &"x".repeat(65_536));
    probe.client().send_raw(&over_cap).await.unwrap();
    let counts = tokio::time::timeout(wait, async {
        tokio::select! {
            biased;
            _ = &mut receiving => panic!("a lost request is not a delivery"),
            counts = &mut changing => counts,
        }
    })
    .await
    .expect("the drop wakes its owner");
    assert_eq!(
        counts,
        LostRequests {
            over_cap: 1,
            queue_full: 0
        }
    );

    // Two commands and two refusals fit; the other three have nowhere to go.
    for id in 1..8 {
        probe
            .client()
            .send_raw(&request(id, "probe", &format!("body-{id}")))
            .await
            .unwrap();
    }
    // Wire-order barriers, as above.
    for client in [probe.client(), target.client()] {
        client
            .call("noded", "noded.ping", serde_json::Value::Null)
            .await
            .unwrap();
    }
    let expected = LostRequests {
        over_cap: 1,
        queue_full: 3,
    };
    assert_eq!(
        tokio::time::timeout(wait, target.lost_changed(counts))
            .await
            .unwrap(),
        expected
    );

    // The receive already waiting takes the first delivery; none is a gap.
    let mut deliveries = vec![receiving.await.unwrap()];
    for _ in 0..3 {
        deliveries.push(target.recv_shared().await.unwrap());
    }
    let accepted: Vec<_> = deliveries
        .iter()
        .filter(|delivery| delivery.delivery() == Delivery::Command)
        .map(|delivery| {
            assert!(delivery.trusted_context().is_some());
            let command = delivery.command();
            (command.command.as_str(), command.body.trim_end())
        })
        .collect();
    assert_eq!(accepted, [("probe", "body-1"), ("probe", "body-2")]);
    assert_eq!(
        deliveries
            .iter()
            .filter(|delivery| delivery.delivery() == Delivery::Refuse)
            .count(),
        2
    );
    assert_eq!(
        target.lost_requests(),
        expected,
        "reading does not reset the counts"
    );
    target.client().close().await;
    probe.client().close().await;
}

#[test]
fn a_lost_request_log_reports_each_change_once_per_window() {
    use crate::native_client::{LostRequestLog, LostRequests};
    let counts = |over_cap, queue_full| LostRequests {
        over_cap,
        queue_full,
    };
    let start = std::time::Instant::now();
    let later = start + LostRequestLog::WINDOW;
    let mut log = LostRequestLog::default();
    assert_eq!(log.due(counts(0, 0), start), None);
    assert_eq!(log.due(counts(1, 0), start), Some(counts(1, 0)));
    assert_eq!(log.due(counts(1, 5), start), None, "inside the window");
    assert_eq!(log.seen(), counts(1, 5), "a held change is still seen");
    assert_eq!(log.due(counts(1, 5), later), Some(counts(1, 5)));
    assert_eq!(log.due(counts(1, 5), later + LostRequestLog::WINDOW), None);
    assert_eq!(log.due(counts(2, 5), later), None);
    assert_eq!(log.flush(counts(2, 5)), Some(counts(2, 5)));
    assert_eq!(log.flush(counts(2, 5)), None);
    assert_eq!(counts(2, 5).to_string(), "over_cap=2 queue_full=5");
}
