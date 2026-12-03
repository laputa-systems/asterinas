// SPDX-License-Identifier: MPL-2.0

use crate::{events::IoEvents, prelude::*, process::signal::Pollee};

pub(crate) struct MessageReceiver<Message> {
    message_queue: Arc<Mutex<MessageQueue<Message>>>,
    pollee: Pollee,
}

pub(super) struct MessageQueue<Message> {
    messages: VecDeque<Message>,
    total_length: usize,
    error: Option<Error>,
}

impl<Message> MessageQueue<Message> {
    /// Creates a pair of a [`MessageQueue`] and a [`MessageReceiver`].
    pub(super) fn new_pair(pollee: Pollee) -> (Arc<Mutex<Self>>, MessageReceiver<Message>) {
        let queue = Arc::new(Mutex::new(Self {
            messages: VecDeque::new(),
            total_length: 0,
            error: None,
        }));
        let receiver = MessageReceiver {
            message_queue: queue.clone(),
            pollee,
        };
        (queue, receiver)
    }

    /// Returns whether the message queue is empty.
    pub(super) fn length(&self) -> usize { self.total_length }

    pub(super) fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Returns whether the message queue contains errors.
    ///
    /// Currently, the message queue contains errors only if the queue is full but the kernel still
    /// wants to enqueue new messages.
    pub(super) fn has_errors(&self) -> bool {
        self.error.is_some()
    }
}

/// Messages that fit into the [`MessageQueue`].
pub(crate) trait QueueableMessage {
    /// Counts and returns the length of the message.
    fn total_len(&self) -> usize;

    /// Returns the reserved queue capacity, including space for a paged reply.
    fn queue_len(&self) -> usize { self.total_len() }
}

impl<Message: QueueableMessage> MessageQueue<Message> {
    /// Dequeues a message if executing the closure returns `Ok((true, _))`.
    ///
    /// The closure will be executed with a reference to the message that is ready to be dequeued
    /// and the length of the message.
    ///
    /// If the queue contains errors (see [`Self::has_errors`]), the error will be cleared and
    /// returned. In this case, the closure will not be executed.
    pub(super) fn dequeue_if<F, R>(&mut self, f: F) -> Result<R>
    where
        F: FnOnce(&Message, usize) -> Result<(bool, R)>,
    {
        if let Some(error) = self.error.take() {
            return Err(error);
        }

        let Some(message) = self.messages.front() else {
            return Err(errno!(EAGAIN, "the receive buffer is empty"));
        };

        let length = message.total_len();
        let reserved = message.queue_len();
        let (should_pop, result) = f(message, length)?;
        if should_pop {
            self.messages.pop_front().unwrap();
            self.total_length -= reserved;
        }

        Ok(result)
    }

    /// Tries to enqueue a new message. Returns `false` if the buffer is full.
    #[must_use]
    pub(self) fn enqueue(&mut self, message: Message) -> bool {
        let length = message.queue_len();

        // Currently, we don't support sending netlink messages between user spaces, so only the
        // kernel can enqueue new messages. If the kernel fails to enqueue a new message, `ENOBUFS`
        // will be returned when userspace calls `recv`.
        if NETLINK_DEFAULT_BUF_SIZE - self.total_length < length {
            self.error = Some(errno!(ENOBUFS, "the receive buffer is full",));
            return false;
        }

        self.messages.push_back(message);
        self.total_length += length;

        true
    }
}

#[must_use]
pub(super) struct ReceiveWakeup {
    pollee: Pollee,
    events: IoEvents,
}

impl ReceiveWakeup {
    pub(super) fn wake(self) {
        self.pollee.notify(self.events);
    }
}

impl<Message: QueueableMessage> MessageReceiver<Message> {
    pub(super) fn enqueue_message(&self, message: Message) {
        self.pollee.notify(self.enqueue(message));
    }

    pub(super) fn enqueue_with_deferred_wakeup(&self, message: Message) -> ReceiveWakeup {
        let events = self.enqueue(message);
        self.pollee.invalidate();
        ReceiveWakeup {
            pollee: self.pollee.clone(),
            events,
        }
    }

    fn enqueue(&self, message: Message) -> IoEvents {
        if self.message_queue.lock().enqueue(message) {
            IoEvents::IN
        } else {
            IoEvents::ERR
        }
    }
}

pub(in crate::net::socket) const NETLINK_DEFAULT_BUF_SIZE: usize = 65536;

#[cfg(ktest)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use ostd::prelude::ktest;

    use crate::{events::Observer, process::signal::PollHandle};

    use super::*;

    impl QueueableMessage for usize {
        fn total_len(&self) -> usize {
            *self
        }
    }

    #[derive(Default)]
    struct Readiness(AtomicUsize);

    impl Observer<IoEvents> for Readiness {
        fn on_events(&self, events: &IoEvents) {
            self.0.fetch_or(events.bits() as usize, Ordering::Relaxed);
        }
    }

    #[ktest]
    fn deferred_wakeup_keeps_fifo_order_and_readiness() {
        let pollee = Pollee::new();
        let (queue, receiver) = MessageQueue::new_pair(pollee.clone());
        let observer = Arc::new(Readiness::default());
        let mut poll = PollHandle::new(Arc::downgrade(&observer) as _);
        assert_eq!(
            pollee.poll_with(IoEvents::IN, Some(&mut poll), IoEvents::empty),
            IoEvents::empty()
        );

        let first = receiver.enqueue_with_deferred_wakeup(1);
        let second = receiver.enqueue_with_deferred_wakeup(2);
        assert_eq!(observer.0.load(Ordering::Relaxed), 0);
        assert_eq!(
            pollee.poll_with(IoEvents::IN, None, || {
                if queue.lock().is_empty() { IoEvents::empty() } else { IoEvents::IN }
            }),
            IoEvents::IN
        );

        second.wake();
        assert_eq!(observer.0.load(Ordering::Relaxed), IoEvents::IN.bits() as usize);
        for expected in [1, 2] {
            assert_eq!(queue.lock().dequeue_if(|message, _length| Ok((true, *message))).unwrap(), expected);
        }
        first.wake();
        assert!(queue.lock().is_empty());
    }
}
