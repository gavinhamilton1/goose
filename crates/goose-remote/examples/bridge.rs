//! Command-line stand-ins for the laptop and the phone.
//!
//! ```text
//! bridge laptop --relay ws://127.0.0.1:8797 --state /tmp/laptop -- goose acp
//! bridge pair   --state /tmp/phone '<pairing code>'
//! bridge check  --state /tmp/phone
//! ```

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use goose_remote::{Device, Host, HostConfig, Identity, PairedHost, PairingOffer, TrustStore};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Role,
}

#[derive(Subcommand)]
enum Role {
    /// Share an ACP agent with paired devices.
    Laptop {
        #[arg(long)]
        relay: String,
        #[arg(long)]
        state: PathBuf,
        /// Approve pairing without asking. For automated tests only.
        #[arg(long)]
        approve_all: bool,
        /// Folder goose works in, whatever the phone asks for.
        #[arg(long, default_value = ".")]
        folder: PathBuf,
        #[arg(last = true, required = true)]
        agent: Vec<String>,
    },
    /// Pair with a laptop.
    Pair {
        #[arg(long)]
        state: PathBuf,
        code: String,
    },
    /// Connect to the paired laptop and talk ACP to its agent.
    Check {
        #[arg(long)]
        state: PathBuf,
        /// Send this prompt in a new session.
        #[arg(long)]
        prompt: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Args::parse().command {
        Role::Laptop {
            relay,
            state,
            approve_all,
            folder,
            agent,
        } => laptop(relay, &state, approve_all, &folder, agent).await,
        Role::Pair { state, code } => pair(&state, &code).await,
        Role::Check { state, prompt } => check(&state, prompt).await,
    }
}

async fn laptop(
    relay: String,
    state: &Path,
    approve_all: bool,
    folder: &Path,
    agent: Vec<String>,
) -> Result<()> {
    let folder = Arc::new(folder.canonicalize()?);
    let agent = Arc::new(agent);
    let host = Host::new(HostConfig {
        relay,
        identity: Identity::load_or_create(&state.join("identity.json"))?,
        trust: TrustStore::new(state.join("trust.json")),
        approve: Box::new(move |request| {
            Box::pin(async move {
                println!(
                    "\"{}\" wants to pair. Code: {}",
                    request.label, request.code
                );
                if approve_all {
                    return true;
                }
                print!("It will be able to run commands here. Do the codes match? [y/N] ");
                std::io::stdout().flush().ok();
                let mut answer = String::new();
                let mut input = BufReader::new(tokio::io::stdin());
                input.read_line(&mut answer).await.is_ok() && answer.trim() == "y"
            })
        }),
        handler: Box::new(move |stream, device| {
            let agent = agent.clone();
            let folder = folder.clone();
            Box::pin(async move {
                println!("{} connected", device.label);
                let mut child = Command::new(&agent[0])
                    .args(&agent[1..])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;
                let mut input = child.stdin.take().context("no stdin")?;
                let mut output = child.stdout.take().context("no stdout")?;
                let (from_phone, mut to_phone) = tokio::io::split(stream);
                tokio::select! {
                    result = copy_requests(from_phone, &mut input, &folder) => result?,
                    result = copy_flushing(&mut output, &mut to_phone) => result?,
                };
                println!("{} disconnected", device.label);
                Ok(())
            })
        }),
    })?;
    let running = tokio::spawn(host.clone().run());
    let code = host.start_pairing().await?.encode()?;
    let picture = qrcode::QrCode::new(&code).map_err(|error| anyhow!("{error}"))?;
    println!(
        "{}",
        picture
            .render::<qrcode::render::unicode::Dense1x2>()
            .build()
    );
    println!("{code}");
    running.await?
}

/// Passes on the phone's messages, but keeps the choice of folder on the laptop.
async fn copy_requests(
    from: impl AsyncRead + Unpin,
    to: &mut (impl AsyncWrite + Unpin),
    folder: &Path,
) -> Result<()> {
    let mut lines = BufReader::new(from).lines();
    while let Some(line) = lines.next_line().await? {
        let mut message: Value = serde_json::from_str(&line)?;
        if let Some(cwd) = message.pointer_mut("/params/cwd") {
            *cwd = json!(folder);
        }
        to.write_all(format!("{message}\n").as_bytes()).await?;
        to.flush().await?;
    }
    Ok(())
}

async fn copy_flushing(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let length = from.read(&mut chunk).await?;
        if length == 0 {
            return Ok(());
        }
        to.write_all(&chunk[..length]).await?;
        to.flush().await?;
    }
}

fn phone(state: &Path) -> Result<Device> {
    let identity = Identity::load_or_create(&state.join("identity.json"))?;
    Ok(Device::new(identity, "Command-line phone"))
}

async fn pair(state: &Path, code: &str) -> Result<()> {
    let offer = PairingOffer::decode(code)?;
    let show = |code| println!("Check that the laptop shows: {code}");
    let (host, _stream) = phone(state)?.pair(&offer, show).await?;
    std::fs::write(state.join("host.json"), serde_json::to_vec(&host)?)?;
    println!("Paired.");
    Ok(())
}

async fn check(state: &Path, prompt: Option<String>) -> Result<()> {
    let host: PairedHost = serde_json::from_slice(&std::fs::read(state.join("host.json"))?)?;
    let started = Instant::now();
    let stream = phone(state)?.connect(&host).await?;
    println!("secure channel: {:?}", started.elapsed());

    let (reader, writer) = tokio::io::split(stream);
    let mut acp = Acp {
        lines: BufReader::new(reader).lines(),
        writer,
        next_id: 0,
    };
    let hello = json!({"protocolVersion": 1, "clientCapabilities": {}});
    let started = Instant::now();
    let info = acp.call("initialize", hello).await?;
    println!("agent: {} ({:?})", info["agentInfo"], started.elapsed());

    let sessions = acp.call("session/list", json!({})).await?;
    let count = sessions["sessions"].as_array().map_or(0, Vec::len);
    println!("sessions: {count}");
    let extensions = acp
        .call("_goose/unstable/config/extensions/list", json!({}))
        .await?;
    let count = extensions["extensions"].as_array().map_or(0, Vec::len);
    println!("extensions: {count}");

    if let Some(text) = prompt {
        let cwd = std::env::temp_dir();
        let session = acp
            .call("session/new", json!({"cwd": cwd, "mcpServers": []}))
            .await?;
        let prompt = json!([{"type": "text", "text": text}]);
        let params = json!({"sessionId": session["sessionId"], "prompt": prompt});
        let done = acp.call("session/prompt", params).await?;
        println!("\nfinished: {}", done["stopReason"]);
    }
    Ok(())
}

struct Acp<R, W> {
    lines: tokio::io::Lines<R>,
    writer: W,
    next_id: u64,
}

impl<R: tokio::io::AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Acp<R, W> {
    async fn send(&mut self, message: Value) -> Result<()> {
        self.writer
            .write_all(format!("{message}\n").as_bytes())
            .await?;
        Ok(self.writer.flush().await?)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        loop {
            let line = self.lines.next_line().await?.context("agent went away")?;
            let message: Value = serde_json::from_str(&line)?;
            if message["id"] == id && message.get("method").is_none() {
                if let Some(error) = message.get("error") {
                    bail!("{method} failed: {error}");
                }
                return Ok(message["result"].clone());
            }
            if message["method"] == "session/update" {
                let update = &message["params"]["update"];
                if update["sessionUpdate"] == "agent_message_chunk" {
                    print!("{}", update["content"]["text"].as_str().unwrap_or_default());
                    std::io::stdout().flush()?;
                }
            } else if let Some(request) = message.get("id") {
                // This tool never approves anything on the owner's behalf.
                let refusal = json!({"code": -32601, "message": "not supported"});
                self.send(json!({"jsonrpc": "2.0", "id": request, "error": refusal}))
                    .await?;
            }
        }
    }
}
