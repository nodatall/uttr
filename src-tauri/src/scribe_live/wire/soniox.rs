//! Soniox sends replaceable partials and append-only final tokens. A released
//! shortcut closes the input stream. Only a finished response authorizes paste.
use super::{
    connect_socket, pcm_bytes, DictationRequestContext, Failure, ReadAudio, Result, Socket,
    ACK_WAIT, FRAME, MAX_PENDING, RATE, WRITE_WAIT,
};
use futures_util::{
    stream::{SplitSink, SplitStream},
    SinkExt, StreamExt,
};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::oneshot,
    time::{interval, timeout, MissedTickBehavior},
};
use tokio_tungstenite::tungstenite::Message;

pub(in crate::scribe_live) const ENDPOINT: &str = "wss://stt-rt.soniox.com/transcribe-websocket";

#[derive(Deserialize)]
struct Response {
    error_code: Option<u16>,
    #[serde(default)]
    finished: bool,
    #[serde(default)]
    tokens: Vec<Token>,
}

#[derive(Deserialize)]
struct Token {
    text: String,
    is_final: bool,
}

async fn receive(mut socket: SplitStream<Socket>) -> Result<String> {
    let mut text = String::new();
    while let Some(message) = socket.next().await {
        let data = match message.map_err(|_| Failure::Connection)? {
            Message::Text(data) => data,
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => return Err(Failure::Connection),
        };
        let response: Response = serde_json::from_str(&data).map_err(|_| Failure::Provider)?;
        if let Some(code) = response.error_code {
            return Err(match code {
                401 | 403 => Failure::Authentication,
                402 | 429 => Failure::Quota,
                _ => Failure::Provider,
            });
        }
        for token in response.tokens {
            if token.is_final && !matches!(token.text.as_str(), "<end>" | "<fin>") {
                text.push_str(&token.text);
            }
        }
        if response.finished {
            return Ok(text.trim().to_owned());
        }
    }
    Err(Failure::Connection)
}

async fn send(socket: &mut SplitSink<Socket, Message>, message: Message) -> Result<()> {
    timeout(WRITE_WAIT, socket.send(message))
        .await
        .map_err(|_| Failure::Timeout("soniox_write"))?
        .map_err(|_| Failure::Connection)
}

async fn stream(
    mut socket: SplitSink<Socket, Message>,
    read: ReadAudio,
    mut finish: oneshot::Receiver<Vec<f32>>,
    context: &DictationRequestContext,
) -> Result<usize> {
    let mut offset = 0;
    let mut tick = interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let (samples, last) = tokio::select! {
            biased;
            recording = &mut finish => (recording.map_err(|_| Failure::Connection)?, true),
            _ = tick.tick() => {
                let read = Arc::clone(&read);
                let Some(chunk) = tokio::task::spawn_blocking(move || read(offset))
                    .await.map_err(|_| Failure::Coverage)? else { continue };
                let chunk = chunk.map_err(|_| Failure::Coverage)?;
                if chunk.len() > MAX_PENDING { return Err(Failure::Coverage); }
                (chunk, false)
            }
        };
        let tail = if last {
            samples.get(offset..).ok_or(Failure::Coverage)?
        } else {
            &samples
        };
        for frame in tail.chunks(FRAME) {
            send(&mut socket, Message::Binary(pcm_bytes(frame, 0).into())).await?;
            offset += frame.len();
            context.record_live_write(frame.len());
        }
        if last {
            // An empty binary frame is ignored by Soniox.
            send(&mut socket, Message::Text("".into())).await?;
            return Ok(offset);
        }
    }
}

pub(in crate::scribe_live) async fn run(
    endpoint: &str,
    key: &str,
    language: Option<&str>,
    read: ReadAudio,
    finish: oneshot::Receiver<Vec<f32>>,
    context: &DictationRequestContext,
) -> Result<String> {
    context.log_attempt("soniox_live", 0, false);
    let socket = connect_socket(endpoint, "authorization", &format!("Bearer {key}")).await?;
    let (mut writer, reader) = socket.split();
    let mut config = json!({
        "model": "stt-rt-v6", "audio_format": "pcm_s16le", "sample_rate": RATE,
        "num_channels": 1, "enable_endpoint_detection": false
    });
    if let Some(code) = language {
        config["language_hints"] = json!([code]);
    }
    send(&mut writer, Message::Text(config.to_string().into())).await?;
    let responses = receive(reader);
    tokio::pin!(responses);
    // Drain provider events while sending. Dropping this future cancels both
    // halves, including while a stop is waiting for the final tokens.
    let count = tokio::select! {
        biased;
        sent = stream(writer, read, finish, context) => sent?,
        early = &mut responses => return Err(early.err().unwrap_or(Failure::Coverage)),
    };
    let text = timeout(ACK_WAIT, responses)
        .await
        .map_err(|_| Failure::Timeout("soniox_finish"))??;
    context.log_attempt("soniox_live", count, true);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scribe_live::{cancel, spawn_live_session, take_for_stop, LiveGate, Provider};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::handshake::server::{Request, Response as Handshake},
        WebSocketStream,
    };

    async fn accept(listener: &TcpListener) -> WebSocketStream<TcpStream> {
        let (stream, _) = timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        accept_hdr_async(stream, |request: &Request, response: Handshake| {
            assert_eq!(request.headers()["authorization"], "Bearer test-local");
            assert!(request.uri().query().is_none());
            Ok(response)
        })
        .await
        .unwrap()
    }

    async fn next(socket: &mut WebSocketStream<TcpStream>) -> Message {
        timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn sends_each_sample_once_and_waits_for_finished_before_returning_final_tokens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (tx, rx) = oneshot::channel();
        let context = DictationRequestContext::new("transcribe", 1, None);
        let stats = context.clone();
        let read: ReadAudio = Arc::new(|offset| (offset == 0).then(|| Ok(vec![0.25; FRAME])));
        let client =
            tokio::spawn(
                async move { run(&url, "test-local", Some("en"), read, rx, &context).await },
            );
        let mut socket = accept(&listener).await;
        let config = next(&mut socket).await.into_text().unwrap();
        assert!(!config.contains("test-local"));
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(config["model"], "stt-rt-v6");
        assert_eq!(config["language_hints"], json!(["en"]));
        assert_eq!(config["sample_rate"], 16000);
        assert_eq!(
            next(&mut socket).await,
            Message::Binary(8192i16.to_le_bytes().repeat(FRAME).into())
        );
        socket.send(Message::text(json!({"tokens":[{"text":"First","is_final":true},{"text":" wrong","is_final":false}]}).to_string())).await.unwrap();
        let mut recording = vec![0.25; FRAME];
        recording.push(-0.25);
        tx.send(recording).unwrap();
        assert_eq!(
            next(&mut socket).await,
            Message::Binary((-8192i16).to_le_bytes().to_vec().into())
        );
        assert_eq!(next(&mut socket).await, Message::text(""));
        socket.send(Message::text(json!({"tokens":[{"text":" last.","is_final":true},{"text":"<end>","is_final":true}]}).to_string())).await.unwrap();
        assert!(!client.is_finished());
        socket
            .send(Message::text(r#"{"finished":true}"#))
            .await
            .unwrap();
        assert_eq!(client.await.unwrap().unwrap(), "First last.");
        assert_eq!(stats.scribe_attempts_for_test(), (1, 1, FRAME + 1));
    }

    #[tokio::test]
    async fn unverified_fn_cannot_connect_and_cancellation_drops_an_admitted_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for (id, gate) in [
            (u64::MAX - 820, LiveGate::Fn(None)),
            (u64::MAX - 821, LiveGate::Open),
        ] {
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let denied = matches!(gate, LiveGate::Fn(None));
            spawn_live_session(
                Provider::Soniox,
                id,
                gate,
                std::time::Instant::now(),
                move |finish| async move {
                    let context = DictationRequestContext::new("transcribe", id, None);
                    run(
                        &url,
                        "test-local",
                        None,
                        Arc::new(|_| None),
                        finish,
                        &context,
                    )
                    .await
                },
            );
            if denied {
                assert!(take_for_stop(id)
                    .unwrap()
                    .finish(vec![0.2; FRAME])
                    .await
                    .is_err());
                assert!(timeout(Duration::from_millis(40), listener.accept())
                    .await
                    .is_err());
                cancel(id);
            } else {
                let mut socket = accept(&listener).await;
                assert!(!next(&mut socket)
                    .await
                    .to_text()
                    .unwrap()
                    .contains("language_hints"));
                cancel(id);
                assert!(!matches!(
                    timeout(Duration::from_secs(1), socket.next())
                        .await
                        .unwrap(),
                    Some(Ok(Message::Binary(_)))
                ));
            }
        }
    }

    #[tokio::test]
    async fn provider_errors_and_disconnect_never_paste_partial_text_or_retry_on_groq() {
        for (response, expected) in [
            (
                json!({"error_code":401,"error_message":"private"}),
                Failure::Authentication,
            ),
            (json!({"error_code":429}), Failure::Quota),
            (
                json!({"tokens":[{"text":"private","is_final":true}]}),
                Failure::Connection,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let (_tx, rx) = oneshot::channel();
            let client = tokio::spawn(async move {
                let context = DictationRequestContext::new("transcribe", 2, None);
                run(&url, "test-local", None, Arc::new(|_| None), rx, &context).await
            });
            let mut socket = accept(&listener).await;
            next(&mut socket).await;
            socket
                .send(Message::text(response.to_string()))
                .await
                .unwrap();
            socket.close(None).await.unwrap();
            assert_eq!(client.await.unwrap(), Err(expected));
            let err = Provider::Soniox.error(expected);
            assert!(!err.is::<crate::dictation_fallback::ProviderFailure>());
            assert!(!err.to_string().contains("private"));
        }
    }
}
