use super::{AgentError as Error, AgentEvent as Event, Input, STOP, TURN, send};
use async_channel::Sender;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::process::ChildStdin;
use tokio::time::Instant;

const FRAME: usize = 512 * 1024;
const TURN_BYTES: usize = 256 * 1024;

pub(super) async fn frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value, Error> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await.map_err(|_| Error::Unavailable)?;
        if buf.is_empty() {
            return Err(if line.is_empty() {
                Error::Unavailable
            } else {
                Error::Protocol
            });
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let count = newline.unwrap_or(buf.len());
        if count > FRAME - line.len() {
            return Err(Error::Limit);
        }
        line.extend_from_slice(&buf[..count]);
        reader.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            let v: Value = serde_json::from_slice(&line).map_err(|_| Error::Protocol)?;
            return (v["jsonrpc"] == "2.0").then_some(v).ok_or(Error::Protocol);
        }
    }
}

pub(super) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

struct Question {
    key: u64,
    rpc: Value,
    once: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Init,
    New,
    Pin(u64),
    Idle,
    Turn(u64),
    Cancelling(u64),
}

pub(super) struct Protocol<'a> {
    pub deadline: Option<Instant>,
    mode: &'a str,
    cwd: &'a Path,
    ready: &'a AtomicBool,
    out: &'a Sender<Event>,
    phase: Phase,
    session: String,
    model: String,
    serial: u64,
    question: Option<Question>,
    delivered: usize,
}

impl<'a> Protocol<'a> {
    pub fn new(
        mode: &'a str,
        cwd: &'a Path,
        startup: Duration,
        ready: &'a AtomicBool,
        out: &'a Sender<Event>,
    ) -> Self {
        Self {
            deadline: Some(Instant::now() + startup),
            mode,
            cwd,
            ready,
            out,
            phase: Phase::Init,
            session: String::new(),
            model: String::new(),
            serial: 2,
            question: None,
            delivered: 0,
        }
    }
    fn emit(&self, event: Event) -> Result<(), Error> {
        // Reserve one terminal slot, so a UI which cannot keep up receives an
        // explicit overflow instead of a truncated success.
        if self.out.len() >= super::EVENT_CAPACITY - 1 {
            return Err(Error::Limit);
        }
        self.out.try_send(event).map_err(|_| Error::Unavailable)
    }
    fn next(&mut self) -> Result<u64, Error> {
        self.serial = self.serial.checked_add(1).ok_or(Error::Limit)?;
        Ok(self.serial)
    }
    fn idle(&mut self, event: Event) -> Result<(), Error> {
        self.phase = Phase::Idle;
        self.deadline = None;
        self.ready.store(true, Ordering::Release);
        self.emit(event)
    }
    pub async fn input(&mut self, action: Input, pipe: &mut ChildStdin) -> Result<(), Error> {
        match action {
            Input::Prompt(text) if self.phase == Phase::Idle => {
                let id = self.next()?;
                self.phase = Phase::Turn(id);
                self.deadline = Some(Instant::now() + TURN);
                self.delivered = 0;
                send(
                    pipe,
                    &request(
                        id,
                        "session/prompt",
                        json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]}),
                    ),
                )
                .await
            }
            Input::Cancel if let Phase::Turn(id) = self.phase => {
                self.phase = Phase::Cancelling(id);
                self.deadline = Some(Instant::now() + STOP);
                if let Some(q) = self.question.take() {
                    send(pipe, &decision(q.rpc, None)).await?;
                }
                send(pipe, &json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}})).await
            }
            Input::Permission(key, yes) if self.question.as_ref().is_some_and(|q| q.key == key) => {
                let q = self.question.take().ok_or(Error::Protocol)?;
                send(pipe, &decision(q.rpc, yes.then_some(q.once))).await
            }
            _ => Ok(()), // stale buttons never authorize another question
        }
    }
    pub async fn frame(&mut self, msg: Value, pipe: &mut ChildStdin) -> Result<(), Error> {
        if let Some(method) = msg["method"].as_str() {
            let params = &msg["params"];
            if let Some(id) = msg.get("id") {
                if !(id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 256)) {
                    return Err(Error::Protocol);
                }
                if method != "session/request_permission" {
                    return send(pipe,&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}})).await;
                }
                let eligible = matches!(self.phase, Phase::Turn(_))
                    && params["sessionId"] == self.session
                    && self.question.is_none()
                    && msg.get("result").is_none()
                    && msg.get("error").is_none();
                if eligible && let Some((once, description)) = question(params) {
                    let key = self.next()?;
                    self.question = Some(Question {
                        key,
                        rpc: id.clone(),
                        once,
                    });
                    return self.emit(Event::Permission {
                        id: key,
                        description,
                    });
                }
                return send(pipe, &decision(id.clone(), None)).await;
            }
            if method == "session/update"
                && !self.session.is_empty()
                && params["sessionId"] == self.session
            {
                let update = &params["update"];
                match update["sessionUpdate"].as_str() {
                    Some("current_mode_update") if update["currentModeId"] != self.mode => {
                        return Err(Error::Protocol);
                    }
                    Some("config_option_update") => {
                        if selected(&update["configOptions"], "model") != Some(self.model.as_str())
                            || selected(&update["configOptions"], "mode") != Some(self.mode)
                        {
                            return Err(Error::Protocol);
                        }
                    }
                    Some("agent_message_chunk")
                        if matches!(self.phase, Phase::Turn(_))
                            && update["content"]["type"] == "text" =>
                    {
                        let text = update["content"]["text"].as_str().ok_or(Error::Protocol)?;
                        self.delivered = self
                            .delivered
                            .checked_add(text.len())
                            .filter(|n| *n <= TURN_BYTES)
                            .ok_or(Error::Limit)?;
                        if !text.is_empty() {
                            self.emit(Event::Text(text.to_owned()))?;
                        }
                    }
                    _ => (), // Do not display thoughts, raw tool results or technical IDs.
                }
            }
            return Ok(());
        }
        let id = msg["id"].as_u64().ok_or(Error::Protocol)?;
        let expected = match self.phase {
            Phase::Init => 1,
            Phase::New => 2,
            Phase::Pin(n) | Phase::Turn(n) | Phase::Cancelling(n) => n,
            Phase::Idle => return Err(Error::Protocol),
        };
        if id != expected {
            return Err(Error::Protocol);
        }
        if msg.get("error").is_some() {
            return Err(if msg["error"]["code"] == -32000 {
                Error::Auth
            } else {
                Error::Unavailable
            });
        }
        let result = &msg["result"];
        match self.phase {
            Phase::Init => {
                if result["protocolVersion"] != 1
                    || result["agentInfo"]["name"] != "OpenCode"
                    || result["agentInfo"]["version"] != "2.7.0"
                {
                    return Err(Error::Protocol);
                }
                self.phase = Phase::New;
                send(
                    pipe,
                    &request(
                        2,
                        "session/new",
                        json!({"cwd":self.cwd.to_str().ok_or(Error::Unavailable)?,"mcpServers":[]}),
                    ),
                )
                .await
            }
            Phase::New => {
                let session = result["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or(Error::Protocol)?;
                if result["modes"]["currentModeId"] != self.mode {
                    return Err(Error::Protocol);
                }
                self.session = session.to_owned();
                let model = selected(&result["configOptions"], "model")
                    .filter(|m| {
                        m.len() <= 256
                            // OpenCode routes this alias to another model after
                            // selection. A concrete model is required for consent.
                            && *m != "github-copilot/auto"
                            && m.split_once('/')
                                .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
                            && m.bytes().all(|b| b.is_ascii_graphic())
                    })
                    .ok_or(Error::Unavailable)?;
                if selected(&result["configOptions"], "mode") != Some(self.mode) {
                    return Err(Error::Protocol);
                }
                self.model = model.to_owned();
                // session/new may only advertise the current account default.
                // Explicitly switch to that exact model before inviting consent.
                let id = self.next()?;
                self.phase = Phase::Pin(id);
                send(
                    pipe,
                    &request(
                        id,
                        "session/set_config_option",
                        json!({"sessionId":self.session,"configId":"model","value":self.model}),
                    ),
                )
                .await
            }
            Phase::Pin(_) => {
                if selected(&result["configOptions"], "model") != Some(self.model.as_str())
                    || selected(&result["configOptions"], "mode") != Some(self.mode)
                {
                    return Err(Error::Protocol);
                }
                self.idle(Event::Ready {
                    model: self.model.clone(),
                })
            }
            Phase::Turn(_) | Phase::Cancelling(_) => {
                if self.question.is_some() {
                    return Err(Error::Protocol);
                }
                match result["stopReason"].as_str() {
                    Some("end_turn") if matches!(self.phase, Phase::Turn(_)) => {
                        self.idle(Event::TurnComplete)
                    }
                    Some("cancelled" | "end_turn") => self.idle(Event::Cancelled),
                    Some("max_tokens" | "max_turn_requests") => Err(Error::Limit),
                    Some("refusal") => Err(Error::Unavailable),
                    _ => Err(Error::Protocol),
                }
            }
            Phase::Idle => Err(Error::Protocol),
        }
    }
}

fn selected<'a>(options: &'a Value, id: &str) -> Option<&'a str> {
    let mut entries = options
        .as_array()?
        .iter()
        .filter(|option| option["id"] == id);
    let entry = entries.next()?;
    if entries.next().is_some() || entry["type"] != "select" {
        return None;
    }
    let current = entry["currentValue"].as_str()?;
    entry["options"]
        .as_array()?
        .iter()
        .any(|opt| opt["value"] == current)
        .then_some(current)
}

fn decision(id: Value, once: Option<String>) -> Value {
    let outcome = once.map_or_else(
        || json!({"outcome":"cancelled"}),
        |id| json!({"outcome":"selected","optionId":id}),
    );
    json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}})
}

fn question(params: &Value) -> Option<(String, String)> {
    let opts = params["options"].as_array()?;
    let mut ids = std::collections::HashSet::new();
    let mut once = None;
    for opt in opts {
        let id = opt["optionId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)?;
        if !ids.insert(id) {
            return None;
        }
        if opt["kind"] == "allow_once" && once.replace(id).is_some() {
            return None;
        }
    }
    let once = once?;
    let tool = &params["toolCall"];
    // Show the full input, not a prettified title which may conceal a second
    // command or destination. Reject opaque/oversized input instead of truncating it.
    let raw = tool["rawInput"].as_object().filter(|o| !o.is_empty())?;
    let name = tool["name"].as_str()?;
    let has = |key: &str| {
        raw.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    let understood = match name {
        "shell" => has("command") && (has("cwd") || has("workdir")),
        "execute" => has("code"),
        "read" => has("filePath") || has("path"),
        "grep" | "glob" => has("pattern"),
        "external_directory" => has("parentDir") || has("path"),
        _ => false,
    };
    if !understood {
        return None;
    }
    let title = tool["title"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))?;
    let description = format!("{name}: {title}\n{}", serde_json::to_string(raw).ok()?);
    let misleading = |c: char| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}')
    };
    if description.len() > 2048 || description.chars().any(misleading) {
        return None;
    }
    Some((once.to_owned(), description))
}
