// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The bounded supervisor hop, retaining context with its command.
use super::supervised::SupervisedDelivery;
use crate::native_client::bounded::OverflowState;
use std::sync::Arc;
use tokio::sync::mpsc;

/// A command with its verified context, or accumulated loss/lifecycle invalidation.
pub enum BoundedDeliveryEvent {
    Command(Box<SupervisedDelivery>),
    /// Lost requests contribute their exact count. A missed id-less notice
    /// contributes one invalidation; it is never an admissible command.
    Overflow {
        dropped: u64,
    },
}

/// Bounded contextual stream surviving reconnects. The native reader holds at
/// most n commands plus min(n, 8) refusals; this hop holds at most n commands.
/// One additional command may be in the supervisor's refusal write and one
/// in this receiver's invalidation-before-command slot. Dequeued
/// commands held by the application are outside this transport bound.
/// Overflow is coalesced: at most one overflow event overtakes queued work
/// before a command turn. Loss counts remain pending during that turn.
pub struct BoundedDeliveryReceiver {
    receiver: mpsc::Receiver<Box<SupervisedDelivery>>,
    overflow: Arc<OverflowState>,
    deferred: Option<Box<SupervisedDelivery>>,
    command_due: bool,
}

impl BoundedDeliveryReceiver {
    pub async fn recv(&mut self) -> Option<BoundedDeliveryEvent> {
        let overflow = self.overflow.clone();
        loop {
            let notified = overflow.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.command_due {
                if let Some(delivery) = self.deferred.take() {
                    self.command_due = false;
                    return Some(BoundedDeliveryEvent::Command(delivery));
                }
                if let Ok(delivery) = self.receiver.try_recv() {
                    self.command_due = false;
                    return Some(BoundedDeliveryEvent::Command(delivery));
                }
            }
            let dropped = overflow.take_pending();
            if dropped != 0 {
                self.command_due = true;
                return Some(BoundedDeliveryEvent::Overflow { dropped });
            }
            if let Some(delivery) = self.deferred.take() {
                return self.deliver(Some(delivery));
            }
            tokio::select! {
                biased;
                delivery = self.receiver.recv() => return self.deliver(delivery),
                _ = &mut notified => continue,
            }
        }
    }

    fn deliver(
        &mut self,
        delivery: Option<Box<SupervisedDelivery>>,
    ) -> Option<BoundedDeliveryEvent> {
        if self.command_due && delivery.is_some() {
            self.command_due = false;
            return delivery.map(BoundedDeliveryEvent::Command);
        }
        // Linearise invalidation against recording loss, also on the deferred path.
        let mut pending = self
            .overflow
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dropped = std::mem::take(&mut *pending);
        if dropped != 0 {
            self.command_due = true;
            self.deferred = delivery;
            Some(BoundedDeliveryEvent::Overflow { dropped })
        } else {
            delivery.map(BoundedDeliveryEvent::Command)
        }
    }
}

pub(crate) struct BoundedDeliverySender {
    sender: mpsc::Sender<Box<SupervisedDelivery>>,
    overflow: Arc<OverflowState>,
}

impl BoundedDeliverySender {
    pub(crate) async fn closed(&self) {
        self.sender.closed().await
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
    pub(crate) fn record_overflow(&self, dropped: u64) {
        self.overflow.record(dropped);
    }
    pub(crate) fn try_send(
        &self,
        delivery: SupervisedDelivery,
    ) -> Result<(), mpsc::error::TrySendError<Box<SupervisedDelivery>>> {
        self.sender.try_send(Box::new(delivery))
    }
}

pub(crate) fn channel(capacity: usize) -> (BoundedDeliverySender, BoundedDeliveryReceiver) {
    let (sender, receiver) = mpsc::channel(capacity);
    let overflow = Arc::new(OverflowState::default());
    (
        BoundedDeliverySender {
            sender,
            overflow: overflow.clone(),
        },
        BoundedDeliveryReceiver {
            receiver,
            overflow,
            deferred: None,
            command_due: false,
        },
    )
}
