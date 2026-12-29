//! Attacks on the encrypted channel by whoever controls the bytes in between.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use goose_remote::session::{self, HostAuth, PendingPairing};
use goose_remote::{DeviceRefused, Identity, PairingOffer, TrustStore, TrustedDevice};
use tempfile::TempDir;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};

const LIFETIME: Duration = Duration::from_secs(60);

struct Laptop {
    identity: Identity,
    trust: TrustStore,
    pending: Mutex<Option<PendingPairing>>,
    prompts: Arc<Mutex<Vec<String>>>,
    approve: bool,
    _dir: TempDir,
}

impl Laptop {
    fn new() -> Arc<Self> {
        Self::with_approval(true)
    }

    fn with_approval(approve: bool) -> Arc<Self> {
        let dir = tempfile::tempdir().unwrap();
        Arc::new(Self {
            identity: Identity::generate().unwrap(),
            trust: TrustStore::new(dir.path().join("private/trust.json")),
            pending: Mutex::new(None),
            prompts: Arc::default(),
            approve,
            _dir: dir,
        })
    }

    fn offer(&self, lifetime: Duration) -> PairingOffer {
        let id = &self.identity;
        let offer =
            PairingOffer::new("wss://relay.example".into(), id.host_id(), id.pin()).unwrap();
        *self.pending.lock().unwrap() = Some(PendingPairing::new(&offer, lifetime).unwrap());
        offer
    }

    fn trust(&self, device: &Identity) {
        self.trust
            .add(TrustedDevice {
                pin: device.pin().to_string(),
                relay_key: "00".repeat(32),
                label: "phone".into(),
            })
            .unwrap();
    }

    /// Accepts one connection and echoes until the stream ends.
    fn serve(
        self: &Arc<Self>,
        io: DuplexStream,
    ) -> tokio::task::JoinHandle<anyhow::Result<Vec<u8>>> {
        let laptop = self.clone();
        tokio::spawn(async move {
            let prompts = laptop.prompts.clone();
            let answer = laptop.approve;
            let auth = HostAuth {
                identity: &laptop.identity,
                trust: &laptop.trust,
                pending: &laptop.pending,
                approve: &move |request| {
                    prompts.lock().unwrap().push(request.code);
                    Box::pin(async move { answer })
                },
            };
            let (mut stream, _) = session::accept(io, auth).await?;
            let mut received = Vec::new();
            let mut chunk = [0; 1024];
            loop {
                let length = stream.read(&mut chunk).await?;
                if length == 0 {
                    return Ok(received);
                }
                received.extend(&chunk[..length]);
                stream.write_all(&chunk[..length]).await?;
                stream.flush().await?;
            }
        })
    }
}

#[tokio::test]
async fn paired_device_can_reconnect_and_exchange_data() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    let offer = laptop.offer(LIFETIME);

    let (near, far) = duplex(4096);
    let serving = laptop.serve(far);
    let mut shown = String::new();
    let mut stream = session::pair(near, &phone, &offer, "My phone", |code| shown = code)
        .await
        .unwrap();
    stream.shutdown().await.unwrap();
    serving.await.unwrap().unwrap();
    assert_eq!(*laptop.prompts.lock().unwrap(), [shown]);

    let (near, far) = duplex(4096);
    laptop.serve(far);
    let mut stream = session::connect(near, &phone, laptop.identity.pin(), "My phone")
        .await
        .unwrap();
    stream.write_all(b"hello").await.unwrap();
    stream.flush().await.unwrap();
    let mut reply = [0; 5];
    stream.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"hello");
}

#[tokio::test]
async fn channel_uses_post_quantum_tls13() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    laptop.trust(&phone);
    let (near, far) = duplex(4096);
    laptop.serve(far);
    let stream = session::connect(near, &phone, laptop.identity.pin(), "p")
        .await
        .unwrap();
    let connection = stream.get_ref().1;
    assert_eq!(
        connection.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    assert_eq!(
        connection.negotiated_key_exchange_group().unwrap().name(),
        rustls::NamedGroup::X25519MLKEM768
    );
}

#[tokio::test]
async fn unpaired_device_is_refused() {
    let laptop = Laptop::new();
    let (near, far) = duplex(4096);
    let serving = laptop.serve(far);
    let stranger = Identity::generate().unwrap();
    assert!(
        session::connect(near, &stranger, laptop.identity.pin(), "p")
            .await
            .is_err()
    );
    assert!(serving.await.unwrap().is_err());
    assert!(laptop.prompts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn removed_device_is_refused() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    laptop.trust(&phone);
    laptop.trust.remove(phone.pin()).unwrap();
    let (near, far) = duplex(4096);
    laptop.serve(far);
    let refusal = session::connect(near, &phone, laptop.identity.pin(), "p")
        .await
        .err()
        .unwrap();
    assert!(refusal.is::<DeviceRefused>());
}

#[tokio::test]
async fn unreadable_trust_file_refuses_everyone() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    laptop.trust(&phone);
    std::fs::write(laptop._dir.path().join("private/trust.json"), "{oops").unwrap();
    let (near, far) = duplex(4096);
    laptop.serve(far);
    assert!(session::connect(near, &phone, laptop.identity.pin(), "p")
        .await
        .is_err());
}

#[tokio::test]
async fn relay_impersonating_the_laptop_is_detected() {
    let real = Laptop::new();
    let impostor = Laptop::new();
    let phone = Identity::generate().unwrap();
    impostor.trust(&phone);
    let (near, far) = duplex(4096);
    let serving = impostor.serve(far);
    assert!(session::connect(near, &phone, real.identity.pin(), "p")
        .await
        .is_err());
    assert!(serving.await.unwrap().is_err());
}

#[tokio::test]
async fn offer_works_once() {
    let laptop = Laptop::new();
    let offer = laptop.offer(LIFETIME);
    for expected in [true, false] {
        let (near, far) = duplex(4096);
        laptop.serve(far);
        let phone = Identity::generate().unwrap();
        let result = session::pair(near, &phone, &offer, "p", |_| {}).await;
        assert_eq!(result.is_ok(), expected);
    }
    assert_eq!(laptop.trust.devices().unwrap().len(), 1);
}

#[tokio::test]
async fn racing_devices_cannot_share_an_offer() {
    let laptop = Laptop::new();
    let offer = laptop.offer(LIFETIME);
    let wins = Arc::new(AtomicUsize::new(0));
    let attempts = (0..8).map(|_| {
        let (near, far) = duplex(4096);
        laptop.serve(far);
        let (offer, wins) = (offer.clone(), wins.clone());
        tokio::spawn(async move {
            let phone = Identity::generate().unwrap();
            if session::pair(near, &phone, &offer, "p", |_| {})
                .await
                .is_ok()
            {
                wins.fetch_add(1, Ordering::SeqCst);
            }
        })
    });
    for attempt in attempts.collect::<Vec<_>>() {
        attempt.await.unwrap();
    }
    assert_eq!(wins.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn expired_wrong_and_declined_offers_fail() {
    let expired = Laptop::new();
    let offer = expired.offer(Duration::ZERO);

    let replaced = Laptop::new();
    let old_offer = replaced.offer(LIFETIME);
    replaced.offer(LIFETIME);

    let declined = Laptop::with_approval(false);
    let declined_offer = declined.offer(LIFETIME);

    for (laptop, offer) in [
        (&expired, offer),
        (&replaced, old_offer),
        (&declined, declined_offer),
    ] {
        let (near, far) = duplex(4096);
        laptop.serve(far);
        let phone = Identity::generate().unwrap();
        assert!(session::pair(near, &phone, &offer, "p", |_| {})
            .await
            .is_err());
        assert!(laptop.trust.devices().unwrap().is_empty());
    }
}

/// Flips one bit in each direction-specific position and checks nothing altered
/// is ever delivered to the application.
#[tokio::test]
async fn altered_traffic_is_never_delivered() {
    for offset in [0, 3, 40, 700, 1400, 2000, 2600, 3000] {
        let laptop = Laptop::new();
        let phone = Identity::generate().unwrap();
        laptop.trust(&phone);
        let (near, relay_near) = duplex(4096);
        let (relay_far, far) = duplex(4096);
        let serving = laptop.serve(far);
        tokio::spawn(async move {
            let (mut from_phone, mut to_phone) = tokio::io::split(relay_near);
            let (mut from_laptop, mut to_laptop) = tokio::io::split(relay_far);
            let forward = async {
                let mut seen = 0;
                let mut chunk = [0; 512];
                while let Ok(length @ 1..) = from_phone.read(&mut chunk).await {
                    if (seen..seen + length).contains(&offset) {
                        chunk[offset - seen] ^= 1;
                    }
                    seen += length;
                    if to_laptop.write_all(&chunk[..length]).await.is_err() {
                        break;
                    }
                }
            };
            let back = tokio::io::copy(&mut from_laptop, &mut to_phone);
            tokio::select! { () = forward => {}, _ = back => {} }
        });
        let message = vec![b'x'; 2000];
        let exchange = async {
            let mut stream = session::connect(near, &phone, laptop.identity.pin(), "p").await?;
            stream.write_all(&message).await?;
            stream.shutdown().await?;
            anyhow::Ok(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), exchange).await;
        let outcome = tokio::time::timeout(Duration::from_secs(5), serving)
            .await
            .unwrap();
        assert!(
            outcome.unwrap().is_err(),
            "bit flip at {offset} went unnoticed"
        );
    }
}

/// Everything a phone sent in one session, resent to the laptop, achieves nothing.
#[tokio::test]
async fn replayed_session_is_refused() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    laptop.trust(&phone);

    let (near, relay_near) = duplex(65536);
    let (relay_far, far) = duplex(65536);
    let serving = laptop.serve(far);
    let recording = Arc::new(Mutex::new(Vec::new()));
    let tape = recording.clone();
    tokio::spawn(async move {
        let (mut from_phone, mut to_phone) = tokio::io::split(relay_near);
        let (mut from_laptop, mut to_laptop) = tokio::io::split(relay_far);
        let forward = async {
            let mut chunk = [0; 4096];
            while let Ok(length @ 1..) = from_phone.read(&mut chunk).await {
                tape.lock().unwrap().extend(&chunk[..length]);
                to_laptop.write_all(&chunk[..length]).await.unwrap();
            }
            to_laptop.shutdown().await.unwrap();
        };
        let _ = tokio::join!(forward, tokio::io::copy(&mut from_laptop, &mut to_phone));
    });
    let mut stream = session::connect(near, &phone, laptop.identity.pin(), "p")
        .await
        .unwrap();
    stream.write_all(b"rm -rf secret-marker").await.unwrap();
    stream.shutdown().await.unwrap();
    drop(stream);
    assert_eq!(serving.await.unwrap().unwrap(), b"rm -rf secret-marker");

    let tape = recording.lock().unwrap().clone();
    assert!(!tape.windows(13).any(|window| window == b"secret-marker"));

    let (mut attacker, far) = duplex(65536);
    let serving = laptop.serve(far);
    attacker.write_all(&tape).await.unwrap();
    attacker.shutdown().await.unwrap();
    assert!(serving.await.unwrap().is_err());
}

/// A relay that cuts the stream cannot make it look like a clean finish.
#[tokio::test]
async fn truncation_is_reported() {
    let laptop = Laptop::new();
    let phone = Identity::generate().unwrap();
    laptop.trust(&phone);
    let (near, relay_near) = duplex(4096);
    let (relay_far, far) = duplex(4096);
    let serving = laptop.serve(far);
    let cut = tokio::spawn(async move {
        let (mut a, mut b) = (relay_near, relay_far);
        let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
    });
    let mut stream = session::connect(near, &phone, laptop.identity.pin(), "p")
        .await
        .unwrap();
    stream.write_all(b"partial").await.unwrap();
    stream.flush().await.unwrap();
    let mut echoed = [0; 7];
    stream.read_exact(&mut echoed).await.unwrap();
    cut.abort();
    assert!(serving.await.unwrap().is_err());
}

#[test]
fn identity_and_pairing_codes_survive_storage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys/identity.json");
    let first = Identity::load_or_create(&path).unwrap();
    let second = Identity::load_or_create(&path).unwrap();
    assert_eq!(first.pin(), second.pin());
    assert_eq!(first.host_id(), second.host_id());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let offer =
        PairingOffer::new("wss://relay.example".into(), first.host_id(), first.pin()).unwrap();
    let decoded = PairingOffer::decode(&offer.encode().unwrap()).unwrap();
    assert_eq!(
        decoded.relay_ticket().unwrap(),
        offer.relay_ticket().unwrap()
    );
    assert!(PairingOffer::decode("gosling-pair:2:e30").is_err());
}
