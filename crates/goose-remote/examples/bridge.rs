//! Command-line stand-ins for the laptop and the phone.
//!
//! ```text
//! bridge laptop --relay ws://127.0.0.1:8797 --state /tmp/laptop --goose target/debug/goose
//! bridge revoke --state /tmp/laptop [phone ID]
//! bridge pair   --state /tmp/phone '<pairing code>'
//! bridge check  --state /tmp/phone
//! ```

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use goose_remote::{
    Agent, Device, Host, HostConfig, Identity, PairedHost, PairingOffer, Pin, TrustStore,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Role,
}

#[derive(Subcommand)]
enum Role {
    /// Share goose with paired phones.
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
        /// The goose to run. It must have `serve --keep-runs`.
        #[arg(long, default_value = "goose")]
        goose: PathBuf,
    },
    /// Revoke a phone and stop its tasks, or list the paired phones.
    Revoke {
        /// The laptop's state folder.
        #[arg(long)]
        state: PathBuf,
        phone: Option<String>,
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
            goose,
        } => laptop(relay, &state, approve_all, &folder, &goose).await,
        Role::Revoke { state, phone } => revoke(&state, phone),
        Role::Pair { state, code } => pair(&state, &code).await,
        Role::Check { state, prompt } => check(&state, prompt).await,
    }
}

async fn laptop(
    relay: String,
    state: &Path,
    approve_all: bool,
    folder: &Path,
    goose: &Path,
) -> Result<()> {
    let (mut child, agent) = start_goose(goose, &folder.canonicalize()?).await?;
    let (give_up, mut gave_up) = mpsc::unbounded_channel();
    let serving = agent.clone();
    let stopping = agent.clone();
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
            let agent = serving.clone();
            Box::pin(async move {
                println!("{} connected", device.label);
                let label = device.label.clone();
                let result = agent.serve(stream, device).await;
                println!("{label} disconnected");
                result
            })
        }),
        revoked: Box::new(move |pin| {
            let agent = stopping.clone();
            let give_up = give_up.clone();
            Box::pin(async move {
                match agent.stop_tasks_of(&pin).await {
                    Ok(()) => println!("A phone was revoked, and its tasks have stopped."),
                    Err(error) => {
                        let error = error.context("a revoked phone's task may still be running");
                        give_up.send(error).ok();
                    }
                }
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
    let mut terminated = signal(SignalKind::terminate())?;
    let result = tokio::select! {
        result = running => result?,
        status = child.wait() => Err(anyhow!("goose stopped: {}", status?)),
        Some(error) = gave_up.recv() => Err(error),
        result = tokio::signal::ctrl_c() => Ok(result?),
        _ = terminated.recv() => Ok(()),
    };
    if let Err(error) = agent.stop_all_tasks().await {
        eprintln!("Stopping goose without waiting for its tasks: {error:#}");
    }
    child.kill().await.ok();
    result
}

/// Starts one goose for every phone, which outlives their connections but not this program.
async fn start_goose(goose: &Path, folder: &Path) -> Result<(Child, Arc<Agent>)> {
    let secret = Uuid::new_v4().to_string();
    let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let mut child = Command::new(goose)
        .args(["serve", "--keep-runs", "--port", &port.to_string()])
        .env("GOOSE_SERVER__SECRET_KEY", &secret)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // So Ctrl-C reaches only this program, which then stops goose's tasks first.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("could not start {}", goose.display()))?;
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).await.is_err() {
        if child.try_wait()?.is_some() {
            bail!("goose stopped at once. This needs a goose that has `serve --keep-runs`.");
        }
        if started.elapsed() > Duration::from_secs(60) {
            bail!("goose didn't start");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let address = format!("ws://127.0.0.1:{port}/acp");
    Ok((child, Agent::new(address, secret, folder.to_path_buf())))
}

/// The laptop program notices this by itself.
fn revoke(state: &Path, phone: Option<String>) -> Result<()> {
    let trust = TrustStore::new(state.join("trust.json"));
    let devices = trust.devices()?;
    let Some(phone) = phone else {
        for device in devices {
            println!("{}  {}", device.pin, device.label);
        }
        return Ok(());
    };
    let device = devices.iter().find(|device| device.pin == phone);
    let device = device.context("no phone has that ID")?;
    trust.remove(Pin::parse(&device.pin)?)?;
    println!("Revoked \"{}\".", device.label);
    Ok(())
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
