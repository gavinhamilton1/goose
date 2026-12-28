//! Proves the phone's identity key can live in hardware: runs the encrypted
//! channel with a key held by this Mac's Secure Enclave.
//!
//! `swiftc examples/enclave/signer.swift -o /tmp/signer`, then pass that path.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use goose_remote::session::{self, HostAuth};
use goose_remote::{Identity, IdentitySigner, TrustStore, TrustedDevice};

#[derive(Debug)]
struct Enclave {
    public_key: Vec<u8>,
    pipes: Mutex<(ChildStdin, BufReader<ChildStdout>)>,
    _child: Child,
}

impl Enclave {
    fn start(helper: &str) -> Result<Self> {
        let mut child = Command::new(helper)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().context("no stdin")?;
        let mut output = BufReader::new(child.stdout.take().context("no stdout")?);
        Ok(Self {
            public_key: read_hex(&mut output)?,
            pipes: Mutex::new((input, output)),
            _child: child,
        })
    }
}

fn read_hex(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let digits = line.trim().as_bytes();
    digits
        .chunks(2)
        .map(|pair| Ok(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?))
        .collect()
}

impl IdentitySigner for Enclave {
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let started = Instant::now();
        let mut pipes = self.pipes.lock().expect("signer lock poisoned");
        let line: String = message.iter().map(|byte| format!("{byte:02x}")).collect();
        writeln!(pipes.0, "{line}")?;
        let signature = read_hex(&mut pipes.1)?;
        println!("enclave signature: {:?}", started.elapsed());
        Ok(signature)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let helper = std::env::args().nth(1).context("pass the signer path")?;
    let phone = Identity::with_signer(Arc::new(Enclave::start(&helper)?), &[7; 32])?;
    let laptop = Identity::generate()?;
    let host = laptop.pin();
    let dir = tempfile::tempdir()?;
    let trust = TrustStore::new(dir.path().join("trust.json"));
    trust.add(TrustedDevice {
        pin: phone.pin().to_string(),
        relay_key: "00".repeat(32),
        label: "enclave".into(),
    })?;
    let (near, far) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(async move {
        let auth = HostAuth {
            identity: &laptop,
            trust: &trust,
            pending: &Mutex::new(None),
            approve: &|_| Box::pin(async { false }),
        };
        session::accept(far, auth).await.map(|_| ())
    });
    let started = Instant::now();
    session::connect(near, &phone, host, "enclave").await?;
    serving.await??;
    println!(
        "authenticated with a hardware key in {:?}",
        started.elapsed()
    );
    Ok(())
}
