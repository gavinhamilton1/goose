//! End to end through a running relay. Start one with `npm run dev` in
//! `services/remote-relay`, then run with `--ignored`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use goose_remote::{
    Device, Host, HostConfig, Identity, PairedHost, PairingRequest, RelayClosed, TrustStore,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const LIMIT: Duration = Duration::from_secs(20);
/// Larger than the flow-control window, so the sender finishes after hanging up.
const BURST: usize = 1500 * 1024;

fn relay_url() -> String {
    std::env::var("GOOSE_REMOTE_TEST_RELAY").unwrap_or_else(|_| "ws://127.0.0.1:8797".into())
}

struct Laptop {
    host: Arc<Host>,
    running: tokio::task::JoinHandle<anyhow::Result<()>>,
    prompts: Arc<Mutex<Vec<PairingRequest>>>,
    revoked: Arc<Mutex<Vec<String>>>,
    released: CancellationToken,
    dir: TempDir,
}

fn laptop() -> Laptop {
    let dir = tempfile::tempdir().unwrap();
    let prompts: Arc<Mutex<Vec<PairingRequest>>> = Arc::default();
    let seen = prompts.clone();
    let revoked: Arc<Mutex<Vec<String>>> = Arc::default();
    let ended = revoked.clone();
    let released = CancellationToken::new();
    let letting_go = released.clone();
    let host = Host::new(HostConfig {
        relay: relay_url(),
        identity: Identity::generate().unwrap(),
        trust: TrustStore::new(dir.path().join("trust.json")),
        approve: Box::new(move |request| {
            seen.lock().unwrap().push(request);
            Box::pin(async { true })
        }),
        handler: Box::new(move |stream, _| {
            let released = letting_go.clone();
            Box::pin(async move {
                let (mut reader, mut writer) = tokio::io::split(stream);
                let mut chunk = vec![0; 64 * 1024];
                loop {
                    let length = reader.read(&mut chunk).await?;
                    if length == 0 {
                        return Ok(());
                    }
                    if &chunk[..length] == b"hold" {
                        // Doesn't notice the relay hanging up, so only the host can end it.
                        let _released = released.clone().drop_guard();
                        writer.write_all(b"held").await?;
                        writer.flush().await?;
                        std::future::pending::<()>().await;
                    }
                    if &chunk[..length] == b"burst" {
                        writer.write_all(&vec![9; BURST]).await?;
                        writer.shutdown().await?;
                        return Ok(());
                    }
                    writer.write_all(&chunk[..length]).await?;
                    writer.flush().await?;
                }
            })
        }),
        revoked: Box::new(move |pin| {
            ended.lock().unwrap().push(pin);
            Box::pin(async {})
        }),
    })
    .unwrap();
    let running = tokio::spawn(host.clone().run());
    Laptop {
        host,
        running,
        prompts,
        revoked,
        released,
        dir,
    }
}

async fn paired() -> (Laptop, Device, PairedHost) {
    let laptop = laptop();
    let phone = Device::new(Identity::generate().unwrap(), "Test phone");
    let offer = laptop.host.start_pairing().await.unwrap();
    let mut shown = String::new();
    let (host, stream) = phone.pair(&offer, |code| shown = code).await.unwrap();
    drop(stream);
    assert_eq!(laptop.prompts.lock().unwrap()[0].code, shown);
    (laptop, phone, host)
}

fn close_code(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<RelayClosed>()
        .map(|closed| closed.code)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn pairs_reconnects_and_moves_bulk_data() {
    let (_laptop, phone, host) = paired().await;
    let started = Instant::now();
    let stream = phone.connect(&host).await.unwrap();
    println!("connect: {:?}", started.elapsed());

    // Well past the 1 MiB window, so flow control has to work both ways.
    let payload: Vec<u8> = (0..8 * 1024 * 1024_u32)
        .map(|n| n as u8 ^ (n >> 11) as u8)
        .collect();
    let expected = payload.clone();
    let (mut reader, mut writer) = tokio::io::split(stream);
    let started = Instant::now();
    let sending = tokio::spawn(async move {
        writer.write_all(&payload).await.unwrap();
        writer.flush().await.unwrap();
        writer
    });
    let mut echoed = vec![0; expected.len()];
    timeout(LIMIT, reader.read_exact(&mut echoed))
        .await
        .unwrap()
        .unwrap();
    assert!(echoed == expected);
    println!("8 MiB echoed in {:?}", started.elapsed());

    let mut stream = reader.unsplit(sending.await.unwrap());
    let mut trips = Vec::new();
    for _ in 0..50 {
        let started = Instant::now();
        stream.write_all(b"ping").await.unwrap();
        stream.flush().await.unwrap();
        stream.read_exact(&mut [0; 4]).await.unwrap();
        trips.push(started.elapsed());
    }
    trips.sort();
    println!("round trip median {:?}, worst {:?}", trips[25], trips[49]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn stalled_phone_does_not_grow_the_relay() {
    let (_laptop, phone, host) = paired().await;
    let mut stream = phone.connect(&host).await.unwrap();
    let chunk = vec![7; 64 * 1024];
    let mut accepted = 0;
    while let Ok(result) = timeout(Duration::from_secs(1), stream.write_all(&chunk)).await {
        result.unwrap();
        accepted += chunk.len();
        assert!(accepted < 16 * 1024 * 1024, "no backpressure");
    }
    println!("sender paused after {accepted} bytes");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn revocation_cuts_the_live_connection_and_blocks_return() {
    let (laptop, phone, host) = paired().await;
    let mut stream = phone.connect(&host).await.unwrap();
    stream.write_all(b"hold").await.unwrap();
    stream.flush().await.unwrap();
    stream.read_exact(&mut [0; 4]).await.unwrap();
    laptop.host.revoke(phone.pin()).unwrap();
    let started = Instant::now();
    let ended = timeout(LIMIT, stream.read(&mut [0; 1])).await.unwrap();
    assert!(!matches!(ended, Ok(1..)));
    timeout(LIMIT, laptop.released.cancelled()).await.unwrap();
    println!("revoked in {:?}", started.elapsed());
    assert!(phone.connect(&host).await.is_err());
    assert_eq!(*laptop.revoked.lock().unwrap(), [phone.pin().to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn revoking_from_another_process_works_even_while_the_phone_is_away() {
    let (laptop, phone, host) = paired().await;
    let trust = TrustStore::new(laptop.dir.path().join("trust.json"));
    trust.remove(phone.pin()).unwrap();
    let started = Instant::now();
    while laptop.revoked.lock().unwrap().is_empty() {
        assert!(started.elapsed() < LIMIT);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("noticed in {:?}", started.elapsed());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(*laptop.revoked.lock().unwrap(), [phone.pin().to_string()]);
    assert!(phone.connect(&host).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn a_new_connection_replaces_the_phones_old_one_only() {
    let (laptop, phone, host) = paired().await;
    let offer = laptop.host.start_pairing().await.unwrap();
    let other = Device::new(Identity::generate().unwrap(), "Other phone");
    let (_, mut others) = other.pair(&offer, |_| {}).await.unwrap();

    let mut old = phone.connect(&host).await.unwrap();
    round_trip(&mut old).await;
    let mut new = phone.connect(&host).await.unwrap();
    let ended = timeout(LIMIT, old.read(&mut [0; 1])).await.unwrap();
    assert!(!matches!(ended, Ok(1..)));
    round_trip(&mut new).await;
    round_trip(&mut others).await;
    assert!(laptop.revoked.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn strangers_and_used_offers_are_turned_away_by_the_relay() {
    let laptop = laptop();
    let offer = laptop.host.start_pairing().await.unwrap();
    let phone = Device::new(Identity::generate().unwrap(), "First");
    let (host, _stream) = phone.pair(&offer, |_| {}).await.unwrap();

    let stranger = Device::new(Identity::generate().unwrap(), "Stranger");
    let error = stranger.connect(&host).await.unwrap_err();
    assert_eq!(close_code(&error), Some(4003));
    let error = stranger.pair(&offer, |_| {}).await.unwrap_err();
    assert_eq!(close_code(&error), Some(4003));
    assert_eq!(laptop.prompts.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn offline_laptop_is_reported() {
    let (laptop, phone, host) = paired().await;
    laptop.running.abort();
    let _ = laptop.running.await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let error = phone.connect(&host).await.unwrap_err();
    assert_eq!(close_code(&error), Some(4004));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn data_sent_just_before_closing_arrives() {
    let (_laptop, phone, host) = paired().await;
    for _ in 0..10 {
        let mut stream = phone.connect(&host).await.unwrap();
        stream.write_all(b"burst").await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut received = Vec::new();
        timeout(LIMIT, stream.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received.len(), BURST);
    }
}

async fn round_trip(stream: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) -> Duration {
    let started = Instant::now();
    stream.write_all(b"ping").await.unwrap();
    stream.flush().await.unwrap();
    timeout(LIMIT, stream.read_exact(&mut [0; 4]))
        .await
        .unwrap()
        .unwrap();
    started.elapsed()
}

/// Long enough for the relay to hibernate, which discards its memory.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn idle_connection_survives_relay_hibernation() {
    let (_laptop, phone, host) = paired().await;
    let mut stream = phone.connect(&host).await.unwrap();
    round_trip(&mut stream).await;
    tokio::time::sleep(Duration::from_secs(35)).await;
    println!(
        "first round trip after idling: {:?}",
        round_trip(&mut stream).await
    );
    println!("new connection after idling: {:?}", {
        let started = Instant::now();
        phone.connect(&host).await.unwrap();
        started.elapsed()
    });
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn phone_gets_back_in_after_the_laptop_returns() {
    let (laptop, phone, host) = paired().await;
    laptop.running.abort();
    let _ = laptop.running.await;
    let _running = tokio::spawn(laptop.host.clone().run());
    let started = Instant::now();
    while phone.connect(&host).await.is_err() {
        assert!(started.elapsed() < LIMIT);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("recovered in {:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running relay"]
async fn connection_timings() {
    let (_laptop, phone, host) = paired().await;
    let mut connects = Vec::new();
    let mut trips = Vec::new();
    for _ in 0..12 {
        let started = Instant::now();
        let mut stream = phone.connect(&host).await.unwrap();
        connects.push(started.elapsed());
        for _ in 0..10 {
            trips.push(round_trip(&mut stream).await);
        }
    }
    connects.sort();
    trips.sort();
    println!("connect median {:?}, worst {:?}", connects[6], connects[11]);
    println!("round trip median {:?}, p95 {:?}", trips[60], trips[114]);
}

#[tokio::test]
async fn a_phone_is_told_when_the_relay_limits_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(socket.read(&mut [0; 4096]).await.unwrap() > 0);
        let reply = b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n";
        socket.write_all(reply).await.unwrap();
    });
    let laptop = Identity::generate().unwrap();
    let host = PairedHost {
        relay,
        host_id: laptop.host_id(),
        host_pin: laptop.pin().to_string(),
    };
    let phone = Device::new(Identity::generate().unwrap(), "Phone");
    let error = phone.connect(&host).await.unwrap_err();
    assert_eq!(close_code(&error), Some(RelayClosed::BUSY));
}
