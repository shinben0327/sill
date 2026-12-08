//! The placeholder that stands for a locked screen, through the real encoder: a dark still that
//! starts with parameter sets and a keyframe, and answers a keyframe request within a frame.
//! Needs GStreamer and an HEVC encoder, but no desktop.

use std::time::Duration;

use sill_core::video::CaptureEvent;
use sill_media::video::{Encoder, Pipeline, STILL_INTERVAL};
use tokio::sync::mpsc;

/// The next access unit, within a few of the still's frames.
async fn next(rx: &mut mpsc::Receiver<CaptureEvent>) -> sill_protocol::video::AccessUnit {
    match tokio::time::timeout(STILL_INTERVAL * 4, rx.recv()).await.expect("a frame in time") {
        Some(CaptureEvent::Frame(unit)) => unit,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs GStreamer and an HEVC encoder"]
async fn the_placeholder_is_a_still_with_keyframes_on_request() {
    let encoder = Encoder::best().expect("an encoder");
    let (tx, mut rx) = mpsc::channel(8);
    let pipeline = Pipeline::still(1706, 1066, "Desk is locked\nUnlock it at the computer to continue", encoder, tx)
        .expect("the still starts");
    let first = next(&mut rx).await;
    assert!(first.is_keyframe && first.parameter_sets.is_some(), "it starts with a keyframe");
    assert_eq!(pipeline.size(), Some((1706, 1066)));
    eprintln!("{encoder:?}: a {}-byte keyframe of black", first.frame.len());
    // A request is answered at the next frame or the one after.
    tokio::time::sleep(Duration::from_millis(100)).await;
    pipeline.request_keyframe();
    let mut keyed = false;
    for _ in 0..2 {
        if next(&mut rx).await.is_keyframe {
            keyed = true;
            break;
        }
    }
    assert!(keyed, "a keyframe on request");
}
