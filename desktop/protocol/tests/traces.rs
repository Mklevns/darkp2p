//! Replays the `rxTraces` and `txTraces` recorded from the web client's
//! `RxStateMachine` and `TxWindow`: every step's return value or abort reason,
//! and the whole state after it.

mod common;

use common::*;
use protocol::ctrl::{AbortReason, Ctrl, ProtocolError, ValidMeta};
use protocol::json::{self, JsonValue, num, obj};
use protocol::transfers::{RxStateMachine, TxConfig, TxWindow};

/// What a step gave: a value (None for a step that returns nothing) or an error.
type Step = Result<Option<JsonValue>, ProtocolError>;

fn expect_step(
    trace: &str,
    index: usize,
    step: &json::JsonObject,
    result: Step,
    state: Option<JsonValue>,
) {
    let where_ = format!("{trace}, step {index} ({})", step.s("op"));
    match (result, step.get("error").and_then(JsonValue::as_str)) {
        (Ok(ret), None) => assert_eq!(ret.as_ref(), step.get("ret"), "{where_}"),
        (Ok(ret), Some(error)) => panic!("{where_}: expected abort reason {error}, got {ret:?}"),
        (Err(e), expected) => assert_eq!(Some(e.reason.wire()), expected, "{where_}: {e}"),
    }
    assert_eq!(state.as_ref(), step.get("state"), "{where_}: state");
}

fn bool_(b: bool) -> Option<JsonValue> {
    Some(JsonValue::Bool(b))
}

fn n(v: u64) -> Option<JsonValue> {
    Some(num(v as i64))
}

fn ctrl_of(v: &JsonValue) -> Option<Ctrl> {
    v.as_obj().map(Ctrl::of)
}

#[test]
fn rx_state_machine_traces() {
    let traces = list(v3(), "rxTraces");
    assert!(traces.len() >= 20);
    for t in traces {
        let mut m: Option<RxStateMachine> = None;
        for (i, step) in t
            .arr("steps")
            .iter()
            .map(|s| s.as_obj().unwrap())
            .enumerate()
        {
            let args = step.arr("args");
            let result: Step = match step.s("op") {
                "new" => {
                    let o = args[0].as_obj().unwrap();
                    let meta = ValidMeta {
                        name: o.s("name").into(),
                        size: o.int("size") as u64,
                        mime: o.s("mime").into(),
                        chunks: o.int("chunks") as u64,
                    };
                    m = Some(RxStateMachine::new(meta));
                    Ok(None)
                }
                op => {
                    let m = m.as_mut().unwrap();
                    match op {
                        "accept" => m.accept().map(|_| None),
                        "decline" => m.decline().map(|_| None),
                        "complete" => m.complete().map(|_| None),
                        "nextReplySeq" => Ok(n(m.next_reply_seq())),
                        "onData" => {
                            m.on_data(int(&args[0]) as u64, int(&args[1]) as usize)
                                .map(|ack| {
                                    Some(obj([(
                                        "ack",
                                        Some(ack.map_or(JsonValue::Null, |a| num(a as i64))),
                                    )]))
                                })
                        }
                        "onDone" => m
                            .on_done(int(&args[0]) as u64, &ctrl_of(&args[1]).unwrap())
                            .map(|ack| Some(obj([("ack", n(ack))]))),
                        "onAbort" => m.on_abort(int(&args[0]) as u64).map(|_| None),
                        "abort" => Ok(bool_(m.abort())),
                        other => panic!("unknown op {other}"),
                    }
                }
            };
            let state = m.as_ref().map(|m| {
                obj([
                    ("phase", Some(json::str(m.phase().wire()))),
                    ("active", bool_(m.active())),
                    ("expectedSeq", n(m.expected_seq())),
                    ("chunks", n(m.chunks())),
                    ("bytes", n(m.bytes())),
                    ("replySeq", n(m.reply_seq())),
                ])
            });
            expect_step(t.s("name"), i, step, result, state);
        }
    }
}

#[test]
fn tx_window_traces() {
    let traces = list(v3(), "txTraces");
    assert!(traces.len() >= 20);
    for t in traces {
        let mut w: Option<TxWindow> = None;
        for (i, step) in t
            .arr("steps")
            .iter()
            .map(|s| s.as_obj().unwrap())
            .enumerate()
        {
            let args = step.arr("args");
            let result: Step = match step.s("op") {
                "new" => {
                    let o = args[0].as_obj().unwrap();
                    let opt = |k: &str| o.get(k).map(int);
                    let defaults = TxConfig::default();
                    let config = TxConfig {
                        window: opt("window").map_or(defaults.window, |v| v as u64),
                        accept_timeout_ms: opt("acceptTimeoutMs")
                            .unwrap_or(defaults.accept_timeout_ms),
                        ack_stall_ms: opt("ackStallMs").unwrap_or(defaults.ack_stall_ms),
                        complete_timeout_ms: opt("completeTimeoutMs")
                            .unwrap_or(defaults.complete_timeout_ms),
                    };
                    // A count that is not a whole number of chunks cannot be a u64: the caller refuses it as the page does.
                    let chunks = o
                        .field("chunks")
                        .as_safe_integer()
                        .and_then(|c| u64::try_from(c).ok())
                        .ok_or_else(|| ProtocolError::integrity("Invalid chunk count"));
                    chunks
                        .and_then(|c| TxWindow::new(c, o.int("now"), config))
                        .map(|made| {
                            w = Some(made);
                            None
                        })
                }
                op => {
                    let w = w.as_mut().unwrap();
                    match op {
                        "canSendData" => Ok(bool_(w.can_send_data())),
                        "nextDataSeq" => w.next_data_seq(int(&args[0])).map(n),
                        "doneSeq" => w.done_seq(int(&args[0])).map(n),
                        "abortSeq" => {
                            let reason = AbortReason::from_wire(args[0].as_str()).unwrap();
                            Ok(Some(
                                w.abort_seq(reason)
                                    .map_or(JsonValue::Null, |s| num(s as i64)),
                            ))
                        }
                        "onReply" => w
                            .on_reply(
                                int(&args[0]) as u64,
                                ctrl_of(&args[1]).as_ref(),
                                int(&args[2]),
                            )
                            .map(|r| Some(json::str(r.wire()))),
                        "timedOut" => Ok(Some(
                            w.timed_out(int(&args[0]))
                                .map_or(JsonValue::Null, |t| json::str(t.wire())),
                        )),
                        "endUnconfirmed" => Ok(bool_(w.end_unconfirmed())),
                        other => panic!("unknown op {other}"),
                    }
                }
            };
            let state = w.as_ref().map(|w| {
                obj([
                    ("phase", Some(json::str(w.phase().wire()))),
                    ("active", bool_(w.active())),
                    ("inFlight", n(w.in_flight())),
                    ("dataSent", n(w.data_sent())),
                    ("acked", n(w.acked())),
                    ("forwardSeq", n(w.forward_seq())),
                    ("expectedReplySeq", n(w.expected_reply_seq())),
                    ("since", Some(num(w.since()))),
                    (
                        "declineReason",
                        Some(
                            w.decline_reason()
                                .map_or(JsonValue::Null, |r| json::str(r.wire())),
                        ),
                    ),
                    (
                        "abortReason",
                        Some(
                            w.abort_reason()
                                .map_or(JsonValue::Null, |r| json::str(r.wire())),
                        ),
                    ),
                    ("doneAcked", bool_(w.done_acked())),
                ])
            });
            expect_step(t.s("name"), i, step, result, state);
        }
    }
}
