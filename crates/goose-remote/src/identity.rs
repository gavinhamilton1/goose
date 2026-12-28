//! Endpoint identities: a P-256 key that authenticates the inner TLS channel,
//! and an unrelated Ed25519 key that only gets a socket past the relay.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rustls::pki_types::CertificateDer;
use rustls::sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey};
use rustls::{SignatureAlgorithm, SignatureScheme};
use serde::{Deserialize, Serialize};

use crate::hex;

/// SHA-256 of an endpoint's SubjectPublicKeyInfo.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pin(pub [u8; 32]);

impl Pin {
    pub fn of_certificate(cert: &CertificateDer<'_>) -> Result<Self> {
        let parsed = webpki::EndEntityCert::try_from(cert)
            .map_err(|error| anyhow!("unusable peer certificate: {error}"))?;
        Ok(Self(crate::sha256(
            parsed.subject_public_key_info().as_ref(),
        )))
    }

    pub fn parse(value: &str) -> Result<Self> {
        Ok(Self(hex::decode_array(value)?))
    }
}

impl fmt::Display for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(&self.0))
    }
}

impl fmt::Debug for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pin({self})")
    }
}

/// A P-256 key that may live in hardware. The private key is never requested,
/// which is what lets the Secure Enclave or Android Keystore implement this.
pub trait IdentitySigner: Send + Sync + fmt::Debug {
    /// Uncompressed SEC1 point (65 bytes).
    fn public_key(&self) -> &[u8];
    /// ECDSA over SHA-256 of `message`, ASN.1 DER encoded.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>>;
}

struct SoftwareSigner(EcdsaKeyPair);

impl fmt::Debug for SoftwareSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SoftwareSigner")
    }
}

impl IdentitySigner for SoftwareSigner {
    fn public_key(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let signature = self
            .0
            .sign(&SystemRandom::new(), message)
            .map_err(|_| anyhow!("signing failed"))?;
        Ok(signature.as_ref().to_vec())
    }
}

#[derive(Clone, Debug)]
struct TlsSigner(Arc<dyn IdentitySigner>);

impl SigningKey for TlsSigner {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| Box::new(self.clone()) as Box<dyn Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

impl Signer for TlsSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        self.0
            .sign(message)
            .map_err(|error| rustls::Error::General(error.to_string()))
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

impl rcgen::PublicKeyData for TlsSigner {
    fn der_bytes(&self) -> &[u8] {
        self.0.public_key()
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for TlsSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.0
            .sign(message)
            .map_err(|_| rcgen::Error::RemoteKeyError)
    }
}

pub struct Identity {
    pin: Pin,
    credentials: Arc<SingleCertAndKey>,
    relay: Ed25519KeyPair,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    tls_pkcs8: String,
    relay_pkcs8: String,
}

impl StoredIdentity {
    fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let tls = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| anyhow!("key generation failed"))?;
        let relay =
            Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| anyhow!("key generation failed"))?;
        Ok(Self {
            tls_pkcs8: STANDARD.encode(tls.as_ref()),
            relay_pkcs8: STANDARD.encode(relay.as_ref()),
        })
    }

    fn into_identity(self) -> Result<Identity> {
        let tls = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            &STANDARD.decode(self.tls_pkcs8)?,
        )
        .map_err(|_| anyhow!("stored TLS key is invalid"))?;
        let relay = Ed25519KeyPair::from_pkcs8(&STANDARD.decode(self.relay_pkcs8)?)
            .map_err(|_| anyhow!("stored relay key is invalid"))?;
        Identity::new(Arc::new(SoftwareSigner(tls)), relay)
    }
}

impl Identity {
    fn new(signer: Arc<dyn IdentitySigner>, relay: Ed25519KeyPair) -> Result<Self> {
        let signer = TlsSigner(signer);
        let certificate = rcgen::CertificateParams::new(vec![crate::tls::SERVER_NAME.to_string()])?
            .self_signed(&signer)?;
        let certificate = certificate.der().clone();
        let pin = Pin::of_certificate(&certificate)?;
        let key = CertifiedKey::new(vec![certificate], Arc::new(signer));
        Ok(Self {
            pin,
            credentials: Arc::new(SingleCertAndKey::from(key)),
            relay,
        })
    }

    pub fn generate() -> Result<Self> {
        StoredIdentity::generate()?.into_identity()
    }

    /// An identity whose TLS key is held elsewhere, such as in phone hardware.
    /// `relay_seed` must be random and kept, or the relay won't know the device.
    pub fn with_signer(signer: Arc<dyn IdentitySigner>, relay_seed: &[u8; 32]) -> Result<Self> {
        let relay = Ed25519KeyPair::from_seed_unchecked(relay_seed)
            .map_err(|_| anyhow!("relay seed is invalid"))?;
        Self::new(signer, relay)
    }

    /// Loads the identity at `path`, creating it with owner-only permissions.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        use fs2::FileExt as _;

        let parent = path.parent().context("identity path has no parent")?;
        crate::storage::ensure_private_dir(parent)?;
        let lock = std::fs::File::create(path.with_extension("lock"))?;
        lock.lock_exclusive()?;

        if !path.exists() {
            let json = serde_json::to_vec(&StoredIdentity::generate()?)?;
            crate::storage::write_private(path, &json)?;
        }
        crate::storage::ensure_private_file(path)?;
        let stored: StoredIdentity =
            serde_json::from_slice(&std::fs::read(path)?).context("identity file is malformed")?;
        stored.into_identity()
    }

    pub fn pin(&self) -> Pin {
        self.pin
    }

    pub(crate) fn credentials(&self) -> Arc<SingleCertAndKey> {
        self.credentials.clone()
    }

    pub fn relay_key(&self) -> [u8; 32] {
        let mut key = [0; 32];
        key.copy_from_slice(self.relay.public_key().as_ref());
        key
    }

    /// The relay addresses a laptop by the hash of its relay key.
    pub fn host_id(&self) -> String {
        hex::encode(&crate::sha256(&self.relay_key()))
    }

    pub(crate) fn sign_for_relay(&self, message: &[u8]) -> Vec<u8> {
        self.relay.sign(message).as_ref().to_vec()
    }
}

pub(crate) fn validate_host_id(value: &str) -> Result<()> {
    if value.len() != 64 || hex::decode_array::<32>(value).is_err() {
        bail!("invalid host id");
    }
    Ok(())
}
