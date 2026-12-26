// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Gold 8779f33 native-session fault tests, included in session_actor::tests.
// Actor-only mechanisms: no application or tab policy is imported.
    fn descriptor(fd: &LaunchFd) -> GrantResult {
        // Read only public descriptor bytes, never copy the seed into a test log.
        let mut header = [0u8; 5];
        assert_eq!(
            unsafe { libc::pread(fd.mapping().0, header.as_mut_ptr().cast(), 5, 0) },
            5
        );
        assert_eq!(header[0], 1);
        let n = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        assert!(n <= 16384);
        let mut json = vec![0; n];
        assert_eq!(
            unsafe { libc::pread(fd.mapping().0, json.as_mut_ptr().cast(), n, 5) },
            n as isize
        );
        serde_json::from_slice(&json).unwrap()
    }

    async fn expire(actor: &mut Actor, id: u64, now: Instant) {
        let record = actor.children[&id].record.clone().unwrap();
        if record.state == BindingState::Revoked {
            return;
        }
        actor
            .connection
            .as_ref()
            .unwrap()
            .session_revoke(record.reference())
            .await
            .unwrap();
        actor.notice_at(&serde_json::json!({"target":record.reference(), "state":"revoked", "broker_epoch":record.broker_epoch}).to_string(), now).await;
        actor
            .children
            .get_mut(&id)
            .unwrap()
            .pending
            .as_mut()
            .unwrap()
            .deadline = 0;
        if let Some(ready) = &mut actor.shared.lock().unwrap().ready {
            ready.deadline = 0;
        }
    }

    #[test]
    fn retired_close_cannot_close_a_rebound_pane_with_the_same_id() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let handle = test_handle(&actor);
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            let retired = actor.children[&1].pane.clone();
            handle.revoke_pane(1);
            actor.close_child(1).await;
            handle.reserve_from(1, now, LaunchSource::User);
            actor.provision_at(now, clock_ms().unwrap()).await;
            let replacement = actor.children[&1].pane.clone();
            assert!(!Arc::ptr_eq(&retired, &replacement));
            actor.close_retired(&retired).await;
            assert!(Arc::ptr_eq(&actor.children[&1].pane, &replacement));
            assert!(replacement.live.load(Ordering::Acquire));
            assert!(handle.poll_launch(1, now).unwrap().is_ok());
            let (_pane, _fd) = handle.prepare(1).unwrap();
            assert!(handle.launched(1));
            actor.shutdown().await;
        });
    }

    #[test]
    fn refused_launch_keeps_broker_code_and_reason_in_diagnostic_and_fallback() {
        let broker = Broker::with_grant_limit(1);
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let handle = test_handle(&actor);
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            let (_pane, _fd) = handle.prepare(1).unwrap();
            // The child has not enrolled: its Pending grant occupies quota.
            actor.provision_at(now, clock_ms().unwrap()).await;
            let reason = actor.shared.lock().unwrap().unavailable[&2].clone();
            assert!(reason.contains("error_code=\"RESOURCE_LIMIT\""), "{reason}");
            assert!(reason.contains("details.reason=\"grant_limit\""), "{reason}");
            assert_eq!(handle.status()["diagnostic"], reason);
            handle.reserve_from(2, now, LaunchSource::User);
            assert_eq!(handle.poll_launch(2, now).unwrap().unwrap_err(), reason);
            assert_eq!(handle.status()["panes"]["2"], format!("no Bus session: {reason}"));
            actor.shutdown().await;
        });
    }

    #[test]
    fn rebind_then_split_reissues_the_retired_lookahead_generation() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.activity.store(0, Ordering::Release);
            let handle = test_handle(&actor);
            let start = Instant::now();
            handle.reserve(1, start);
            actor.provision_at(start, clock_ms().unwrap()).await;
            assert_eq!(actor.grant_creates, 0);
            // The actor can expire the reservation before the pane worker.
            // Preserve the reason that lets the untouched shell rebind.
            actor.provision_at(start + Duration::from_secs(3), clock_ms().unwrap()).await;
            assert!(handle.never_minted(1));
            assert_eq!(handle.poll_launch(1, start + Duration::from_secs(3)).unwrap().unwrap_err(), "no user presence at launch");
            handle.activity(); // first physical key, while the old shell reaps
            let now = Instant::now();
            let clock = clock_ms().unwrap();
            // Retirement's queued Provision may run before the rebind reserve.
            actor.provision_at(now, clock).await;
            assert_eq!(actor.shared.lock().unwrap().ready.as_ref().unwrap().pane.id, 2);
            let old_key = actor.children[&2].pane.public_key;
            handle.reserve_from(1, now, LaunchSource::User);
            actor.provision_at(now, clock).await;
            let (_pane1, _fd1) = handle.prepare(1).unwrap();
            assert!(handle.launched(1));
            actor.provision_at(now, clock).await;
            handle.reserve_from(2, now, LaunchSource::User);
            let split = handle.poll_launch(2, now);
            eprintln!("rebind then split: {split:?}; {}", handle.status());
            assert!(matches!(split, Some(Ok(()))), "pane 2 must bind: {split:?}");
            let (_pane2, fd2) = handle.prepare(2).unwrap();
            let grant = descriptor(&fd2);
            assert_ne!(grant.grant.public_key, old_key);
            assert_eq!(grant.record.pane_generation, Some(DecimalU64(2)));
            assert!(handle.launched(2));
            actor.shutdown().await;
        });
    }

    #[test]
    fn three_pane_launches_receive_bundles_within_one_mint_cycle() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let start = Instant::now();
            let base = clock_ms().unwrap();
            actor.provision_at(start, base).await;
            let handle = test_handle(&actor);
            for id in 1..=3 { handle.reserve(id, start); }
            let mut launches = Vec::new();
            let mut keys = std::collections::HashSet::new();
            for id in 1..=3 {
                assert!(handle.poll_launch(id, start).unwrap().is_ok());
                let launch = handle.prepare(id).unwrap();
                assert!(keys.insert(descriptor(&launch.1).grant.public_key));
                launches.push(launch);
                actor.provision_at(start, base).await;
            }
            assert_eq!(actor.grant_creates, 4, "three panes and one look-ahead, once per key");
            let delivered: Vec<_> = (1..=3).map(|id| handle.launched(id)).collect();
            let next = actor.shared.lock().unwrap().ready.as_ref().map(|r| r.pane.id);
            actor.shutdown().await;
            assert_eq!(
                delivered,
                vec![true, true, true],
                "each opened shell needs its sealed launch descriptor before it can attach; pool now targets {next:?}"
            );
        });
    }

    #[test]
    fn a_pane_the_actor_expired_between_polls_reports_its_final_status() {
        let broker = Broker::start();
        let paused = broker.pause();
        let supervisor = Supervisor::with_options(broker.options(), broker.url.clone()).unwrap();
        let handle = &supervisor.handle;
        let now = Instant::now();
        handle.reserve(1, now);
        assert!(handle.poll_launch(1, now).is_none());
        {
            // What provision_at and grant_at do when the deadline passes first.
            let mut shared = handle.1.lock().unwrap();
            NativeSession::advance(&mut shared, 1);
            shared
                .status
                .insert(1, "no Bus session: 3 s launch deadline elapsed".into());
        }
        let result = handle.poll_launch(1, now + Duration::from_millis(3001));
        assert!(result.unwrap().unwrap_err().contains("deadline"));
        assert!(handle.poll_launch(2, now).is_none(), "an unknown pane stays pending");
        drop(paused);
    }

    #[test]
    fn constructing_the_owner_and_reserving_a_pane_is_not_presence() {
        let broker = Broker::start();
        let paused = broker.pause();
        let supervisor = Supervisor::with_options(broker.options(), broker.url.clone()).unwrap();
        let handle = &supervisor.handle;
        assert_eq!(handle.2.load(Ordering::Acquire), 0);
        let now = Instant::now();
        handle.reserve(1, now);
        assert!(handle.poll_launch(1, now).is_none());
        assert!(handle.poll_launch(1, now + Duration::from_millis(2999)).is_none());
        assert_eq!(handle.poll_launch(1, now + Duration::from_secs(3)).unwrap().unwrap_err(), BROKER_UNAVAILABLE);
        assert_eq!(handle.2.load(Ordering::Acquire), 0);
        assert_eq!(handle.creates_for_test(1), 0);
        assert!(!handle.launched(1));
        drop(paused);
    }

    #[test]
    fn stalled_mint_ack_after_deadline_is_closed_not_delivered() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let handle = test_handle(&actor);
            let now = Instant::now();
            handle.reserve(1, now);
            let paused = broker.pause();
            {
                let provisioning = actor.provision_at(now, clock_ms().unwrap());
                tokio::pin!(provisioning);
                tokio::select! {
                    _ = &mut provisioning => panic!("broker must be stalled"),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                }
                assert!(handle.poll_launch(1, now + Duration::from_millis(2999)).is_none());
                assert!(handle.poll_launch(1, now + Duration::from_secs(3)).unwrap().is_err());
                drop(paused);
                provisioning.await;
            }
            assert!(handle.1.lock().unwrap().ready.is_none());
            assert!(!handle.launched(1));
            assert!(!actor.children.contains_key(&1));
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_mints_fresh_key_once() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            let handle = test_handle(&actor);
            let old_key = actor.children[&1].pane.public_key;
            // Age just the look-ahead window; the key remains under its floor.
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            handle.reserve(1, now);
            let count = actor.grant_creates;
            actor.provision_at(now, clock_ms().unwrap()).await;
            assert!(handle.poll_launch(1, now).unwrap().is_ok());
            let launch = handle.prepare(1).unwrap();
            assert_ne!(descriptor(&launch.1).grant.public_key, old_key);
            assert_eq!(actor.grant_creates, count + 1);
            assert_eq!(vec![handle.launched(1)], vec![true]);
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_keygen_failure_retains_slot_and_retries_before_deadline() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let handle = NativeSession(tx, actor.shared.clone(), actor.activity.clone());
            handle.reserve(1, now);
            assert!(matches!(rx.try_recv(), Ok(Request::Provision)));
            // Invalidate the published descriptor before observing the retained
            // slot: withdraw_ready replaces its latch without closing the key.
            actor.withdraw_ready();
            let old = actor.children[&1].pane.clone();
            let floor = actor.children[&1].retry.mint_after;
            let generation = old.generation.load(Ordering::Acquire);
            actor.faults.keygen = true;
            actor.provision_at(now, clock_ms().unwrap()).await;
            assert!(Arc::ptr_eq(&actor.children[&1].pane, &old));
            assert!(old.live.load(Ordering::Acquire), "keygen must precede close_child");
            assert_eq!(old.generation.load(Ordering::Acquire), generation);
            assert_eq!(actor.children[&1].retry.mint_after, floor);
            assert!(!actor.children[&1].on_demand);
            assert_eq!(actor.grant_creates, 1);
            assert!(actor.shared.lock().unwrap().unavailable[&1].contains("injected keygen"));
            assert_eq!(actor.provisioned, None);
            let retry = now + Duration::from_millis(100);
            assert!(handle.poll_launch(1, retry).is_none());
            assert!(matches!(rx.try_recv(), Ok(Request::Provision)));
            actor.provision_at(retry, clock_ms().unwrap()).await;
            assert!(handle.poll_launch(1, retry).unwrap().is_ok());
            let launch = handle.prepare(1).unwrap();
            assert_ne!(descriptor(&launch.1).grant.public_key, old.public_key);
            assert_eq!(actor.grant_creates, 2);
            assert!(now.elapsed() < Duration::from_secs(3));
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_failed_on_demand_retains_key_and_floor() {
        let broker = Broker::start();
        runtime().block_on(async {
            for uncertain_ack in [false, true] {
                let mut actor = test_actor(&broker);
                actor.connect().await;
                let now = Instant::now();
                actor.provision_at(now, clock_ms().unwrap()).await;
                expire(&mut actor, 1, now + GRANT_LIFETIME).await;
                let handle = test_handle(&actor);
                handle.reserve(1, now);
                actor.faults.create_ack = uncertain_ack;
                actor.faults.fetch = !uncertain_ack;
                actor.provision_at(now, clock_ms().unwrap()).await;
                let key = actor.children[&1].pane.public_key;
                let generation = actor.children[&1].pane.generation.load(Ordering::Acquire);
                let floor = actor.children[&1].retry.mint_after;
                assert!(actor.children[&1].on_demand);
                if uncertain_ack { assert!(floor.is_some()); }
                let creates = actor.grant_creates;
                actor.provision_at(now, clock_ms().unwrap()).await;
                assert_eq!(actor.children[&1].pane.public_key, key);
                assert_eq!(actor.children[&1].pane.generation.load(Ordering::Acquire), generation);
                if uncertain_ack {
                    assert_eq!(actor.children[&1].retry.mint_after, floor);
                    assert_eq!(actor.grant_creates, creates);
                } else {
                    assert_eq!(actor.grant_creates, creates + 1, "pre-create failure retries the same key");
                }
                actor.shutdown().await;
            }
        });
    }

    #[test]
    fn pending_floor_second_staleness_never_rotates_again() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            let handle = test_handle(&actor);
            handle.reserve(1, now);
            actor.provision_at(now, clock_ms().unwrap()).await;
            let key = actor.children[&1].pane.public_key;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            actor.provision_at(now, clock_ms().unwrap()).await;
            assert_eq!(actor.grant_creates, 2);
            assert_eq!(actor.children[&1].pane.public_key, key);
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_deadline_during_rpc_without_poll_withdraws() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            let old_key = actor.children[&1].pane.public_key;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            let handle = test_handle(&actor);
            handle.reserve(1, now);
            let arrived = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            actor.faults.grant_ack_gate = Some((arrived.clone(), release.clone()));
            {
                let provisioning = actor.provision_at(now, clock_ms().unwrap());
                tokio::pin!(provisioning);
                tokio::select! {
                    _ = &mut provisioning => panic!("mint must await ACK"),
                    _ = arrived.notified() => {},
                }
                // Inject expiry without polling: the actor must enforce it too.
                handle.1.lock().unwrap().waiting.front_mut().unwrap().1 = Instant::now();
                release.notify_one();
                provisioning.await;
            }
            assert!(handle.1.lock().unwrap().ready.is_none());
            assert!(!actor.children.contains_key(&1));
            assert_eq!(actor.grant_creates, 2);
            // Rotation also withdraws the old look-ahead for this pane. The
            // late replacement must have exactly one withdrawal of its own.
            assert_eq!(actor.faults.withdraws.len(), 2);
            assert_eq!(actor.faults.withdraws.iter().filter(|(id, key)| *id == 1 && *key != old_key).count(), 1);
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_deadline_during_direct_grant_without_poll_withdraws() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            let handle = test_handle(&actor);
            handle.reserve(1, now);
            actor.faults.fetch = true;
            actor.provision_at(now, clock_ms().unwrap()).await;
            let arrived = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            actor.faults.grant_ack_gate = Some((arrived.clone(), release.clone()));
            {
                let granting = actor.grant(1);
                tokio::pin!(granting);
                tokio::select! {
                    _ = &mut granting => panic!("grant must await ACK"),
                    _ = arrived.notified() => {},
                }
                handle.1.lock().unwrap().waiting.front_mut().unwrap().1 = Instant::now();
                release.notify_one();
                assert!(matches!(granting.await, Err(SessionFailure::ScopeMismatch)));
            }
            assert!(handle.1.lock().unwrap().ready.is_none());
            assert!(!actor.children.contains_key(&1));
            assert_eq!(actor.grant_creates, 1);
            assert_eq!(actor.faults.withdraws.len(), 1);
            assert_eq!(actor.faults.withdraws[0].0, 1);
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_without_presence_falls_back_immediately() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            actor.activity.store(0, Ordering::Release);
            let handle = test_handle(&actor);
            handle.reserve_from(1, now, LaunchSource::Bus);
            actor.provision_at(now, clock_ms().unwrap()).await;
            assert!(handle.poll_launch(1, now).unwrap().unwrap_err().contains("presence"));
            assert_eq!(actor.grant_creates, 1);
            assert_eq!(handle.2.load(Ordering::Acquire), 0);
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_stalled_mint_is_closed_after_deadline() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            let handle = test_handle(&actor);
            handle.reserve(1, now);
            let arrived = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            actor.faults.grant_ack_gate = Some((arrived.clone(), release.clone()));
            {
                let provisioning = actor.provision_at(now, clock_ms().unwrap());
                tokio::pin!(provisioning);
                tokio::select! {
                    _ = &mut provisioning => panic!("on-demand mint must wait for broker"),
                    _ = arrived.notified() => {},
                }
                assert!(handle.poll_launch(1, now + Duration::from_millis(2999)).is_none());
                assert!(handle.poll_launch(1, now + Duration::from_secs(3)).unwrap().unwrap_err().contains("deadline"));
                release.notify_one();
                provisioning.await;
            }
            assert!(!handle.launched(1));
            assert!(handle.prepare(1).is_none());
            assert!(handle.1.lock().unwrap().ready.is_none());
            assert!(!actor.children.contains_key(&1));
            assert_eq!(actor.grant_creates, 2, "one look-ahead and one on-demand mint");
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_floor_two_late_panes_bind_fifo_with_fresh_keys() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let now = Instant::now();
            actor.provision_at(now, clock_ms().unwrap()).await;
            let mut keys = std::collections::HashSet::new();
            keys.insert(actor.children[&1].pane.public_key);
            expire(&mut actor, 1, now + GRANT_LIFETIME).await;
            let handle = test_handle(&actor);
            handle.reserve(1, now);
            handle.reserve(2, now);
            let mut launches = Vec::new();
            for id in 1..=2 {
                let count = actor.grant_creates;
                actor.provision_at(now, clock_ms().unwrap()).await;
                assert_eq!(actor.grant_creates, count + 1);
                assert!(handle.poll_launch(id, now).unwrap().is_ok());
                if id == 1 { assert!(handle.poll_launch(2, now).is_none()); }
                let launch = handle.prepare(id).unwrap();
                assert!(keys.insert(descriptor(&launch.1).grant.public_key));
                assert!(handle.prepare(id).is_none(), "one-time consumption");
                launches.push(launch);
            }
            assert_eq!(actor.grant_creates, 3);
            assert!(handle.launched(1) && handle.launched(2));
            actor.shutdown().await;
        });
    }

    #[test]
    fn pending_deadline_and_cancel_withdraw_before_late_delivery() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let handle = test_handle(&actor);
            let now = Instant::now();
            handle.reserve(1, now);
            actor.provision_at(now, clock_ms().unwrap()).await;
            let old = actor.children[&1].pane.clone();
            assert!(handle.poll_launch(1, now + Duration::from_secs(3)).unwrap().unwrap_err().contains("deadline"));
            assert!(!old.live.load(Ordering::Acquire));
            assert!(!old.launched.load(Ordering::Acquire));
            assert!(handle.1.lock().unwrap().ready.is_none());
            actor.close_child(1).await;
            assert!(!actor.children.contains_key(&1));

            handle.reserve(42, now);
            actor.provision_at(now, clock_ms().unwrap()).await;
            let old = actor.children[&42].pane.clone();
            handle.revoke_pane(42);
            assert!(!old.live.load(Ordering::Acquire));
            assert!(handle.poll_launch(42, now).is_none());
            assert!(handle.1.lock().unwrap().ready.is_none());
            actor.close_child(42).await;
            assert!(!actor.children.contains_key(&42));
            actor.shutdown().await;
        });
    }

    #[test]
    fn bus_reservation_does_not_refresh_presence() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.activity.store(0, Ordering::Release);
            let handle = test_handle(&actor);
            let now = Instant::now();
            handle.reserve_from(41, now, LaunchSource::Bus);
            assert_eq!(handle.2.load(Ordering::Acquire), 0);
            assert_eq!(handle.poll_launch(41, now).unwrap().unwrap_err(), "no user presence at launch");
            assert_eq!(actor.grant_creates, 0);
            actor.shutdown().await;
        });
    }

    #[test]
    fn bus_without_presence_falls_back_immediately_with_or_without_slot() {
        let broker = Broker::start();
        runtime().block_on(async {
            for slot in [false, true] {
                let mut actor = test_actor(&broker);
                actor.connect().await;
                let now = Instant::now();
                if slot { actor.provision_at(now, clock_ms().unwrap()).await; }
                let before = actor.grant_creates;
                actor.activity.store(0, Ordering::Release);
                let handle = test_handle(&actor);
                handle.reserve_from(1, now, LaunchSource::Bus);
                assert_eq!(handle.poll_launch(1, now).unwrap().unwrap_err(), "no user presence at launch");
                assert_eq!(actor.grant_creates, before);
                assert_eq!(handle.2.load(Ordering::Acquire), 0);
                assert!(!handle.launched(1));
                actor.shutdown().await;
            }
        });
    }

    #[test]
    fn physical_input_wakes_a_startup_reservation_before_the_renew_tick() {
        let broker = Broker::start();
        let supervisor = Supervisor::with_options(broker.options(), broker.url.clone()).unwrap();
        let handle = &supervisor.handle;
        let start = Instant::now();
        handle.reserve(1, start);
        // Let connection and the initial no-presence provisioning finish.
        std::thread::sleep(Duration::from_millis(200));
        assert!(handle.poll_launch(1, Instant::now()).is_none());
        assert_eq!(handle.2.load(Ordering::Acquire), 0);
        handle.activity();
        loop {
            if let Some(result) = handle.poll_launch(1, Instant::now()) {
                result.unwrap();
                let (_pane, _fd) = handle.prepare(1).unwrap();
                assert!(handle.launched(1));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn startup_reservation_binds_after_input_inside_the_launch_window() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.activity.store(0, Ordering::Release);
            let handle = test_handle(&actor);
            let now = Instant::now();
            handle.reserve(1, now);
            assert!(handle.poll_launch(1, now).is_none());
            actor.provision_at(now, clock_ms().unwrap()).await;
            assert_eq!(actor.grant_creates, 0);
            handle.activity();
            let input = now + Duration::from_millis(100);
            actor.provision_at(input, clock_ms().unwrap()).await;
            assert!(handle.poll_launch(1, input).unwrap().is_ok());
            let (_pane, _fd) = handle.prepare(1).unwrap();
            assert!(handle.launched(1));
            actor.shutdown().await;
        });
    }

    #[test]
    fn pool_failure_latches_distinguish_free_retry_from_uncertain_mint() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.faults.memfd = true;
            actor.provision().await;
            assert_eq!(actor.provisioned, None);
            assert_eq!(actor.grant_creates, 1);
            actor.provision().await;
            assert!(actor.shared.lock().unwrap().ready.is_some());
            assert_eq!(actor.grant_creates, 1, "retry delivery of the known grant");
            let (_pane, fd) = test_handle(&actor).prepare(1).unwrap();
            drop(fd);
            // Failure before create sends nothing, so no slot latch may remain.
            actor.faults.fetch = true;
            actor.provision().await;
            assert_eq!(actor.provisioned, None);
            assert_eq!(actor.grant_creates, 1);
            actor.faults.create_ack = true;
            actor.provision().await;
            assert_eq!(actor.provisioned, Some(2));
            let count = actor.grant_creates;
            actor.provision().await;
            assert_eq!(
                actor.grant_creates, count,
                "uncertain ACK must retain hold/floor"
            );
            actor.shutdown().await;
        });
    }

    #[test]
    fn gap_storms_cannot_reset_live_child_mint_floor() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let start = Instant::now();
            actor.provision_at(start, clock_ms().unwrap()).await;
            let (_pane, fd) = test_handle(&actor).prepare(1).unwrap();
            drop(fd);
            for round in 1..=3 {
                let after = actor.children[&1].retry.mint_after.unwrap();
                expire(&mut actor, 1, after - GRANT_LIFETIME).await;
                for _ in 0..32 {
                    actor.reconcile().await;
                }
                assert_eq!(actor.grant_creates, round as usize);
                actor.retry_due(after - Duration::from_millis(1)).await;
                assert_eq!(actor.grant_creates, round as usize);
                actor.retry_due(after).await;
                assert_eq!(actor.grant_creates, round as usize + 1);
            }
            actor.shutdown().await;
        });
    }

    #[test]
    fn quota_refusal_clears_pool_latch_and_retries_without_a_new_event() {
        let broker = Broker::with_grant_limit(1);
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.provision().await;
            let (_pane, fd) = test_handle(&actor).prepare(1).unwrap();
            drop(fd);
            actor.provision().await;
            assert_eq!(actor.provisioned, None);
            assert!(actor.shared.lock().unwrap().ready.is_none());
            let first = actor.children[&1].record.as_ref().unwrap().reference();
            actor
                .connection
                .as_ref()
                .unwrap()
                .session_revoke(first)
                .await
                .unwrap();
            actor.provision().await; // next renew tick, no reconnect / input
            assert_eq!(
                actor.shared.lock().unwrap().ready.as_ref().unwrap().pane.id,
                2
            );
            actor.shutdown().await;
        });
    }

    #[test]
    fn replacement_withdraws_generation_two_bundle_before_await() {
        for consume_during_reconnect in [false, true] {
            let mut broker = Broker::start();
            runtime().block_on(async {
                let mut actor = test_actor(&broker);
                actor.connect().await;
                let start = Instant::now();
                let base = clock_ms().unwrap();
                actor.provision_at(start, base).await;
                expire(&mut actor, 1, start + GRANT_LIFETIME).await;
                let after = actor.children[&1].retry.mint_after.unwrap();
                actor.provision_at(after, base + 60_000).await;
                let after_replacement = actor.children[&1].retry.mint_after.unwrap();
                let (old, old_epoch, key) = {
                    let shared = actor.shared.lock().unwrap();
                    let ready = shared.ready.as_ref().unwrap();
                    let grant = descriptor(&ready.fd);
                    assert_eq!(grant.record.pane_generation, Some(DecimalU64(2)));
                    (
                        ready.pane.clone(),
                        grant.record.broker_epoch,
                        grant.grant.public_key,
                    )
                };
                let handle = test_handle(&actor);
                broker.bounce();
                let paused = broker.pause();
                {
                    let connecting = actor.connect();
                    tokio::pin!(connecting);
                    tokio::select! {
                        _ = &mut connecting => panic!("paused broker should delay reconnect"),
                        _ = tokio::time::sleep(Duration::from_millis(20)) => {},
                    }
                    assert!(handle.1.lock().unwrap().ready.is_none());
                    assert!(!old.live.load(Ordering::Acquire));
                    assert!(!old.launched.load(Ordering::Acquire));
                    if consume_during_reconnect {
                        assert!(handle.prepare(1).is_none());
                    }
                    drop(paused);
                    connecting.await;
                }
                actor.provision_at(after_replacement, base + 120_000).await;
                {
                    let shared = actor.shared.lock().unwrap();
                    let grant = descriptor(&shared.ready.as_ref().unwrap().fd);
                    assert_ne!(grant.record.broker_epoch, old_epoch);
                    assert_eq!(grant.record.pane_generation, Some(DecimalU64(1)));
                    if !consume_during_reconnect {
                        assert_eq!(grant.grant.public_key, key);
                    } else {
                        assert_eq!(grant.record.pane_id, Some(DecimalU64(2)));
                    }
                }
                actor.shutdown().await;
            });
        }
    }

    #[test]
    fn real_uds_resume_retains_parent_and_reconciles_lost_grant_ack() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = Actor {
                grant_creates: 0,
                renews: 0,
                faults: TestFaults::default(),
                options: broker.options(),
                url: broker.url.clone(),
                key: fresh_key().unwrap(),
                connection: None,
                lost: LostRequestLog::default(),
                parent: None,
                own_lease: None,
                lease_losses: Arc::default(),
                renew_due: tokio::time::Instant::now(),
                children: HashMap::new(),
                shared: Arc::new(std::sync::Mutex::new(Shared::default())),
                provisioned: None,
                pool_key: None,
                activity: Arc::new(AtomicU64::new(clock_ms().unwrap())),
                startup: None,
            };
            actor.connect().await;
            let parent = actor.parent.clone().unwrap();
            let key = fresh_key().unwrap();
            actor.children.insert(
                1,
                Child {
                    pane: Arc::new(PaneState {
                        id: 1,
                        generation: AtomicU64::new(1),
                        live: AtomicBool::new(true),
                        launched: AtomicBool::new(true),
                        control_ready: AtomicBool::new(false),
                        public_key: HexBytes(key.verifying_key().to_bytes()),
                        binding: std::sync::Mutex::new(None),
                    }),
                    record: None,
                    retry: Retry {
                        external: true,
                        ..Retry::default()
                    },
                    pending: None,
                    on_demand: false,
                },
            );
            let grant = actor.grant(1).await.unwrap();
            // Model a committed create whose reply did not reach the supervisor.
            actor.children.get_mut(&1).unwrap().record = None;
            actor.connection.as_ref().unwrap().client().close().await;
            actor.connect().await;
            let resumed = actor.parent.as_ref().unwrap();
            assert_eq!(resumed.record_id, parent.record_id);
            assert_eq!(resumed.incarnation, parent.incarnation);
            assert!(resumed.binding_generation.0 > parent.binding_generation.0);
            let reconciled = actor.grant(1).await.unwrap();
            assert_eq!(reconciled.grant.grant_id, grant.grant.grant_id);
            assert_eq!(reconciled.record.record_id, grant.record.record_id);
            actor.close_child(1).await;
            actor.connection.as_ref().unwrap().client().close().await;
        });
    }

    #[test]
    fn renew_interval_keeps_a_third_and_the_margin_in_hand() {
        for (lease, seconds) in [
            (Some(15_000), 8),
            (Some(21_000), 14),
            (Some(30_000), 20),
            (Some(90_000), 60),
            (Some(120_000), 60),
            (Some(1_000), 2),
            (None, 10),
        ] {
            assert_eq!(
                renew_interval(lease),
                Duration::from_secs(seconds),
                "{lease:?}"
            );
        }
    }

    /// Counts the housekeeping ticks that flush aged input permits.
    #[derive(Default)]
    struct FlushCounter {
        wake: Arc<tokio::sync::Notify>,
        flushes: AtomicU64,
    }
    impl ControlLane for FlushCounter {
        fn wake(&self) -> Arc<tokio::sync::Notify> {
            self.wake.clone()
        }
        fn invalidate(&self, _: Option<&RecordRef>) {}
        fn flush_notices<'a>(&'a self, _: &'a VerifiedConnection) -> LaneFuture<'a, ()> {
            self.flushes.fetch_add(1, Ordering::AcqRel);
            Box::pin(async {})
        }
        fn dispatch<'a>(
            &'a self,
            _: &'a VerifiedConnection,
            _: &'a SessionRecord,
            _: &'a (Hello, Deadline),
            _: &'a ::bus::native_client::VerifiedCommand,
        ) -> LaneFuture<'a, ControlReply> {
            unreachable!("no request is sent to this lane")
        }
    }

    /// The real run loop against the real broker's 15 s lease. A window of 62 s
    /// (`TERM_RENEW_WINDOW_S=62`) makes the printed count the rate per minute.
    #[test]
    fn run_loop_renews_every_eight_seconds_of_the_brokers_lease() {
        let window: u64 = std::env::var("TERM_RENEW_WINDOW_S")
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or(12);
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            // No user presence: an idle attachment with no pool mints.
            actor.activity.store(0, Ordering::Release);
            actor.renews = 0;
            let lane = Arc::new(FlushCounter::default());
            let control: Arc<dyn ControlLane> = lane.clone();
            actor.shared.lock().unwrap().control = Some(Arc::downgrade(&control));
            let (_requests, receiver) = tokio::sync::mpsc::unbounded_channel();
            let _ = tokio::time::timeout(Duration::from_secs(window), actor.run(receiver)).await;
            println!("renews={} in {window}s", actor.renews);
            // Connecting renewed, so then one every 8 s.
            assert_eq!(actor.renews as u64, window / 8);
            // Housekeeping is still every 5 s.
            assert!(lane.flushes.load(Ordering::Acquire) >= window.div_ceil(5));
            assert!(actor.own_lease.is_some());
            actor.shutdown().await;
        });
    }

    #[test]
    fn one_failed_renewal_is_retried_on_the_same_attachment() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.renews = 0;
            actor.faults.renew = 1;
            assert!(actor.renew_parent().await);
            assert_eq!(actor.renews, 2);
            assert!(actor.own_lease.is_some());
            let next = actor.renew_due - tokio::time::Instant::now();
            assert!(next > Duration::from_secs(4) && next <= Duration::from_secs(8));
            actor.shutdown().await;
        });
    }

    #[test]
    fn two_failed_renewals_reconnect_from_the_run_loop() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.activity.store(0, Ordering::Release);
            actor.faults.renew = 2;
            assert!(!actor.renew_parent().await);
            assert!(actor.own_lease.is_none());
            let before = actor.connection.clone().unwrap();
            actor.faults.renew = 2;
            let (_requests, receiver) = tokio::sync::mpsc::unbounded_channel();
            let _ = tokio::time::timeout(Duration::from_secs(4), actor.run(receiver)).await;
            assert!(!Arc::ptr_eq(&before, actor.connection.as_ref().unwrap()));
            assert!(actor.own_lease.is_some());
            actor.shutdown().await;
        });
    }

    /// A grant can hold the task for two RPC budgets, so a renewal due within
    /// them goes first; one that is not due soon costs nothing.
    #[test]
    fn a_grant_renews_first_only_when_the_renewal_is_due_soon() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.renews = 0;
            // No such child: the grant itself ends at once.
            assert!(actor.grant_at(u64::MAX, Instant::now(), false).await.is_err());
            assert_eq!(actor.renews, 0);
            actor.renew_due = tokio::time::Instant::now() + Duration::from_secs(3);
            assert!(actor.grant_at(u64::MAX, Instant::now(), false).await.is_err());
            assert_eq!(actor.renews, 1);
            assert!(actor.renew_due > tokio::time::Instant::now() + 2 * RPC_BUDGET);
            // A renewal that fails ends the grant before its own requests.
            actor.renew_due = tokio::time::Instant::now();
            actor.faults.renew = 2;
            actor.faults.fetch = true;
            assert!(actor.grant_at(u64::MAX, Instant::now(), false).await.is_err());
            assert!(actor.own_lease.is_none());
            assert!(actor.faults.fetch, "the grant itself did not start");
            actor.shutdown().await;
        });
    }

    /// Counts full invalidations and the requests that reach the lane.
    #[derive(Default)]
    struct FenceProbe {
        wake: Arc<tokio::sync::Notify>,
        invalidated: AtomicU64,
        served: AtomicU64,
    }
    impl ControlLane for FenceProbe {
        fn wake(&self) -> Arc<tokio::sync::Notify> {
            self.wake.clone()
        }
        fn invalidate(&self, target: Option<&RecordRef>) {
            if target.is_none() {
                self.invalidated.fetch_add(1, Ordering::AcqRel);
            }
        }
        fn flush_notices<'a>(&'a self, _: &'a VerifiedConnection) -> LaneFuture<'a, ()> {
            Box::pin(async {})
        }
        fn dispatch<'a>(
            &'a self,
            _: &'a VerifiedConnection,
            _: &'a SessionRecord,
            _: &'a (Hello, Deadline),
            _: &'a ::bus::native_client::VerifiedCommand,
        ) -> LaneFuture<'a, ControlReply> {
            self.served.fetch_add(1, Ordering::AcqRel);
            Box::pin(async { ControlReply::ok(serde_json::json!({})) })
        }
    }

    /// A request already queued holds its own copy of the lease. Losing the
    /// lease must refuse it all the same, also once a later renewal succeeds.
    #[test]
    fn a_refused_renewal_fences_the_request_already_queued() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            let lane = Arc::new(FenceProbe::default());
            let control: Arc<dyn ControlLane> = lane.clone();
            actor.shared.lock().unwrap().control = Some(Arc::downgrade(&control));
            let caller =
                match NodedClient::connect_unix("", &broker.url, &broker.options(), None).await {
                    Ok(UnixConnectOutcome::VerifiedUnix(caller)) => caller,
                    _ => panic!("verified caller required"),
                };
            let connection = actor.connection.clone().unwrap();
            let parent = actor.parent.clone().unwrap();
            let headers = Default::default();
            let call =
                caller
                    .client()
                    .call_with_headers_raw(&parent.name, "term.session", &headers, "{}");
            let arrive = async {
                loop {
                    let event = connection.recv_shared().await.expect("a live connection");
                    if event.command().command == "term.session" {
                        break event;
                    }
                }
            };
            let event = tokio::select! {
                event = arrive => event,
                _ = call => panic!("nothing answers this request"),
                () = tokio::time::sleep(3 * RPC_BUDGET) => panic!("the request did not arrive"),
            };
            let job = Dispatch {
                control: control.clone(),
                connection: connection.clone(),
                parent,
                own: actor.own_lease.clone().unwrap(),
                fence: actor.lease_fence(),
                event,
            };
            // With the lease held it is served.
            assert_eq!(job.serve().await.rc, 0);
            assert_eq!(lane.served.load(Ordering::Acquire), 1);

            let invalidated = lane.invalidated.load(Ordering::Acquire);
            actor.faults.renew_expired = true;
            assert!(!actor.renew_parent().await);
            assert_eq!(lane.invalidated.load(Ordering::Acquire), invalidated + 1);
            let refused = job.serve().await;
            assert_eq!(refused.rc, 10);
            assert!(refused.body.contains("FORBIDDEN"), "{}", refused.body);

            // The next renewal earns a new lease; the old request stays refused.
            assert!(actor.renew_parent().await);
            assert!(actor.own_lease.is_some());
            assert_eq!(job.serve().await.rc, 10);
            assert_eq!(lane.served.load(Ordering::Acquire), 1);
            caller.client().close().await;
            actor.shutdown().await;
        });
    }

    #[test]
    fn an_expired_lease_is_not_retried() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            actor.renews = 0;
            actor.faults.renew_expired = true;
            assert!(!actor.renew_parent().await);
            assert_eq!(actor.renews, 1);
            actor.shutdown().await;
        });
    }

    #[test]
    fn a_refused_renewal_is_not_retried() {
        let broker = Broker::start();
        runtime().block_on(async {
            let mut actor = test_actor(&broker);
            actor.connect().await;
            // A stale reference: the broker answers, and the answer is no.
            actor.parent.as_mut().unwrap().binding_generation.0 += 1;
            actor.renews = 0;
            assert!(!actor.renew_parent().await);
            assert_eq!(actor.renews, 1);
            actor.shutdown().await;
        });
    }

