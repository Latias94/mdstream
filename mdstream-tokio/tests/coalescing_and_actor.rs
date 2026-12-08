use std::time::Duration;

use mdstream::{LimitKind, Limits, MdStream, StreamError};
use mdstream_tokio::{
    ActorError, ChunkCoalescer, CoalescerOptions, StreamActorOptions, spawn_stream,
};
use tokio::{sync::mpsc::error::TryRecvError, time};

#[test]
fn fifty_chunks_share_one_push() {
    let mut stream = MdStream::new();
    let mut coalescer = ChunkCoalescer::new(CoalescerOptions {
        max_chunks: 50,
        ..CoalescerOptions::default()
    });

    for count in 1..=50 {
        assert_eq!(coalescer.push_chunk("é"), count == 50);
        assert_eq!(coalescer.pending_chunks(), count);
        assert_eq!(coalescer.pending_bytes(), count * 2);
    }
    assert!(coalescer.deadline().is_some());
    assert_eq!(stream.metrics().push_calls, 0);
    assert!(coalescer.flush_into(&mut stream).unwrap().is_some());
    assert_eq!(stream.metrics().push_calls, 1);
    assert_eq!(stream.document().source(), "é".repeat(50));
    assert!(coalescer.is_empty());
    assert_eq!(coalescer.pending_chunks(), 0);
    assert_eq!(coalescer.deadline(), None);
    assert_eq!(coalescer.flush_into(&mut stream).unwrap(), None);
    assert_eq!(stream.metrics().push_calls, 1);
}

#[test]
fn disabled_newline_trigger_respects_byte_and_chunk_limits() {
    let mut stream = MdStream::new();
    let mut coalescer = ChunkCoalescer::new(CoalescerOptions {
        max_bytes: 4,
        max_chunks: 3,
        flush_on_newline: false,
        ..CoalescerOptions::default()
    });

    assert!(!coalescer.push_chunk("a\n"));
    assert!(coalescer.push_chunk("é"));
    coalescer.flush_into(&mut stream).unwrap();
    assert!(!coalescer.push_chunk("b"));
    assert!(!coalescer.push_chunk("\n"));
    assert!(coalescer.push_chunk("c"));
    coalescer.flush_into(&mut stream).unwrap();
    assert_eq!(stream.document().source(), "a\néb\nc");
    assert_eq!(stream.metrics().push_calls, 2);
}

#[test]
fn empty_batches_reset_their_deadline_without_pushing() {
    let mut stream = MdStream::new();
    let mut coalescer = ChunkCoalescer::new(CoalescerOptions::default());
    assert!(!coalescer.push_chunk(""));
    assert!(coalescer.is_empty());
    assert_eq!(coalescer.pending_chunks(), 1);
    assert!(coalescer.deadline().is_some());
    assert_eq!(coalescer.flush_into(&mut stream).unwrap(), None);
    assert_eq!(coalescer.pending_chunks(), 0);
    assert_eq!(coalescer.deadline(), None);
    assert_eq!(stream.metrics().push_calls, 0);
}

#[tokio::test(start_paused = true)]
async fn newline_flushes_immediately() {
    let (handle, mut updates, task) = spawn_stream(MdStream::new(), StreamActorOptions::default());
    handle.push("first").await.unwrap();
    handle.push("\nsecond").await.unwrap();

    let state = handle
        .inspect(|doc, metrics| (doc.source().to_owned(), metrics.push_calls))
        .await
        .unwrap();
    assert_eq!(state, ("first\nsecond".into(), 1));
    assert!(updates.try_recv().is_ok());
    assert_eq!(updates.try_recv(), Err(TryRecvError::Empty));
    drop(handle);
    task.await.unwrap();
}

#[tokio::test]
async fn deadline_flushes_without_more_input() {
    time::pause();
    let options = StreamActorOptions {
        coalescer: CoalescerOptions {
            max_delay: Duration::from_millis(64),
            flush_on_newline: false,
            ..CoalescerOptions::default()
        },
        ..StreamActorOptions::default()
    };
    let (handle, mut updates, task) = spawn_stream(MdStream::new(), options);
    handle.push("first\n").await.unwrap();
    assert_eq!(handle.inspect(|_, m| m.push_calls).await.unwrap(), 0);

    time::advance(Duration::from_millis(32)).await;
    handle.push("second").await.unwrap();
    assert_eq!(handle.inspect(|_, m| m.push_calls).await.unwrap(), 0);
    assert_eq!(updates.try_recv(), Err(TryRecvError::Empty));

    time::advance(Duration::from_millis(32)).await;
    // Let the timer driver process the deadline, with room for millisecond rounding.
    time::timeout(Duration::from_millis(4), updates.recv())
        .await
        .expect("the first chunk's deadline should flush the batch")
        .unwrap();
    let state = handle
        .inspect(|doc, metrics| (doc.source().to_owned(), metrics.push_calls))
        .await
        .unwrap();
    assert_eq!(state, ("first\nsecond".into(), 1));
    drop(handle);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn commands_emit_core_updates_in_order() {
    let (handle, mut updates, task) = spawn_stream(MdStream::new(), StreamActorOptions::default());
    let mut direct = MdStream::new();

    handle.push("before reset").await.unwrap();
    let first_push = direct.push("before reset").unwrap();
    let flushed = handle.flush().await.unwrap();
    assert_eq!(flushed, direct.flush().unwrap());

    handle.push("discard this").await.unwrap();
    let reset = handle.reset().await.unwrap();
    assert_eq!(reset, direct.reset());
    assert!(reset.full_reset);

    handle.push("after reset").await.unwrap();
    let second_push = direct.push("after reset").unwrap();
    let finished = handle.finish().await.unwrap();
    assert_eq!(finished, direct.finish().unwrap());
    assert!(finished.is_finished);

    for expected in [first_push, flushed, reset, second_push, finished] {
        assert_eq!(updates.try_recv().unwrap(), expected);
    }
    assert_eq!(updates.try_recv(), Err(TryRecvError::Empty));
    drop(handle);
    let stream = task.await.unwrap();
    assert_eq!(stream.document(), direct.document());
    assert_eq!(stream.metrics(), direct.metrics());
}

#[tokio::test(start_paused = true)]
async fn a_slow_update_consumer_backpressures_producers_without_dropping_updates() {
    let options = StreamActorOptions {
        channel_capacity: 1,
        ..StreamActorOptions::default()
    };
    let (handle, mut updates, task) = spawn_stream(MdStream::new(), options);
    handle.push("one\n").await.unwrap();
    assert_eq!(handle.inspect(|_, m| m.push_calls).await.unwrap(), 1);

    handle.try_push("two\n").unwrap();
    handle.push("three\n").await.unwrap();
    assert_eq!(handle.try_push("overflow"), Err(ActorError::Full));
    drop(handle);

    let mut direct = MdStream::new();
    for chunk in ["one\n", "two\n", "three\n"] {
        assert_eq!(updates.recv().await.unwrap(), direct.push(chunk).unwrap());
    }
    assert_eq!(updates.recv().await, None);
    assert_eq!(task.await.unwrap().document(), direct.document());
}

#[tokio::test(start_paused = true)]
async fn failed_batches_report_limits_and_leave_actor_usable() {
    let stream = MdStream::builder()
        .limits(Limits {
            max_source_bytes: 4,
            ..Limits::default()
        })
        .build()
        .unwrap();
    let (handle, mut updates, task) = spawn_stream(stream, StreamActorOptions::default());
    let limit = ActorError::Stream(StreamError::LimitExceeded {
        kind: LimitKind::SourceBytes,
        limit: 4,
        actual: 5,
    });

    handle.push("1234\n").await.unwrap();
    assert_eq!(handle.flush().await, Err(limit.clone()));
    handle.push("12345").await.unwrap();
    assert_eq!(handle.finish().await, Err(limit));
    assert_eq!(updates.try_recv(), Err(TryRecvError::Empty));
    assert!(
        handle
            .inspect(|doc, _| doc.source().is_empty() && !doc.is_finished())
            .await
            .unwrap()
    );

    handle.push("fine").await.unwrap();
    assert!(handle.finish().await.unwrap().is_finished);
    drop(handle);
    let stream = task.await.unwrap();
    assert_eq!(stream.document().source(), "fine");
    assert_eq!(stream.metrics().push_calls, 1);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_last_handle_drains_input_and_returns_the_stream() {
    let (handle, mut updates, task) = spawn_stream(
        MdStream::new(),
        StreamActorOptions {
            channel_capacity: 1,
            ..StreamActorOptions::default()
        },
    );
    let other = handle.clone();
    handle.try_push("last batch").unwrap();
    assert_eq!(other.try_push("not queued"), Err(ActorError::Full));
    drop(handle);
    drop(other);

    let stream = task.await.unwrap();
    assert_eq!(stream.document().source(), "last batch");
    assert_eq!(stream.metrics().push_calls, 1);
    assert!(!stream.document().is_finished());
    assert!(updates.try_recv().is_ok());
    assert_eq!(updates.try_recv(), Err(TryRecvError::Disconnected));
}

#[tokio::test(start_paused = true)]
async fn issue_3_nested_fence_is_closed_and_visible_before_finish() {
    let (handle, _updates, task) = spawn_stream(MdStream::new(), StreamActorOptions::default());
    for chunk in ["- one:\n\n  ```", "cpp\n", "  x", "\n", "  ```\n"] {
        handle.push(chunk).await.unwrap();
    }

    handle
        .inspect(|doc, metrics| {
            assert!(!doc.is_finished());
            let code = doc
                .nodes()
                .find(|node| node.code_language() == Some("cpp"))
                .unwrap();
            assert!(code.is_closed());
            assert_eq!(doc.display_text(code.id()).as_deref(), Some("x\n"));
            assert_eq!(metrics.push_calls, 4);
        })
        .await
        .unwrap();
    drop(handle);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn recv_then_inspect_does_not_deadlock_when_update_channel_is_full() {
    let (handle, mut updates, task) = spawn_stream(
        MdStream::new(),
        StreamActorOptions {
            channel_capacity: 1,
            coalescer: CoalescerOptions {
                flush_on_newline: true,
                ..CoalescerOptions::default()
            },
        },
    );

    let producer_handle = handle.clone();
    let producer = tokio::spawn(async move {
        for chunk in ["one\n", "two\n", "three\n"] {
            producer_handle.push(chunk).await.unwrap();
        }
        producer_handle.finish().await.unwrap();
    });

    let mut seen = 0usize;
    while let Some(update) = updates.recv().await {
        seen += 1;
        // Inspecting while the actor may be blocked publishing the next update must not deadlock.
        let source_len = handle.inspect(|doc, _| doc.source().len()).await.unwrap();
        assert!(source_len > 0);
        if update.is_finished {
            break;
        }
    }
    assert!(seen >= 3);
    producer.await.unwrap();
    drop(handle);
    let stream = task.await.unwrap();
    assert_eq!(stream.document().source(), "one\ntwo\nthree\n");
}

#[tokio::test(start_paused = true)]
async fn cancelled_flush_does_not_swallow_pending_batch_error() {
    let stream = MdStream::builder()
        .limits(Limits {
            max_source_bytes: 4,
            ..Limits::default()
        })
        .build()
        .unwrap();
    let (handle, _updates, task) = spawn_stream(stream, StreamActorOptions::default());

    handle.push("1234\n").await.unwrap();
    tokio::task::yield_now().await;
    handle.inspect(|_, _| ()).await.unwrap();

    // Start a flush future, enqueue its command, let the actor send its oneshot reply,
    // then cancel the future before polling the oneshot result.
    {
        let flush_fut = handle.flush();
        tokio::pin!(flush_fut);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(std::future::Future::poll(flush_fut.as_mut(), &mut cx).is_pending());
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        handle.inspect(|_, _| ()).await.unwrap();
    }

    assert!(matches!(
        handle.finish().await,
        Err(ActorError::Stream(StreamError::LimitExceeded {
            kind: LimitKind::SourceBytes,
            limit: 4,
            actual: 5,
        }))
    ));
    drop(handle);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn oversized_chunk_on_empty_coalescer_does_not_pin_peak_capacity() {
    let mut coalescer = ChunkCoalescer::new(CoalescerOptions {
        max_bytes: 32,
        ..CoalescerOptions::default()
    });
    let mut stream = MdStream::new();
    let big = "a".repeat(20_000);
    assert!(coalescer.push_chunk(&big));
    coalescer.flush_into(&mut stream).unwrap();
    assert!(
        coalescer.buffer_capacity() <= 4096,
        "oversized buffer capacity {} should be released after discard",
        coalescer.buffer_capacity()
    );
}
