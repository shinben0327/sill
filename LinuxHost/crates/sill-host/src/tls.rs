//! TLS as Sill speaks it: TLS 1.3 only, a self-signed P-256 certificate on each side, each side
//! trusting the other by its key's SPKI fingerprint and nothing else, no session tickets and no
//! resumption (`RemoteTLS.options` on the Mac).
//!
//! The host decides trust from the key *and* the application protocol (`DoorPolicy.trusts`):
//! `sill/1` for a paired key, `sill-pair/1` for any key that may pair. Apple's verify block sees
//! both at once; rustls's client-certificate verifier does not see the ALPN, so the door reads the
//! ClientHello first ([`tokio_rustls::LazyConfigAcceptor`]), picks the protocol from what the
//! device offers (it offers exactly one), and builds a [`ServerConfig`] for that connection whose
//! verifier knows the protocol. A refused key fails the handshake, as on the Mac.
//!
//! [`client_config`] is the device's side, used by the tests and by `sill-linux` tools that act
//! as a device.

use std::fmt;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};
use sill_protocol::identity::{fingerprint_of_certificate, Fingerprint, Identity};

/// The one provider: aws-lc-rs, which offers the post-quantum hybrid key exchange (X25519MLKEM768)
/// that current iOS releases offer too, falling back to X25519.
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// aws-lc-rs's verification algorithms; [`PinVerifier`] narrows them to ECDSA P-256 with SHA-256, the
/// only key either side ever has, by refusing every other scheme before verifying.
fn algorithms() -> WebPkiSupportedAlgorithms {
    rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms
}

/// A trust decision about a peer's key fingerprint.
pub type TrustFn = Arc<dyn Fn(&Fingerprint) -> bool + Send + Sync>;

/// Pins the peer's certificate by its key: `trust` decides from the SPKI fingerprint alone.
/// Used for both directions.
pub struct PinVerifier {
    trust: TrustFn,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for PinVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinVerifier").finish_non_exhaustive()
    }
}

impl PinVerifier {
    /// A verifier that admits keys for which `trust` says yes.
    pub fn new(trust: TrustFn) -> PinVerifier {
        PinVerifier {
            trust,
            algorithms: algorithms(),
        }
    }

    fn check(&self, end_entity: &CertificateDer<'_>) -> Result<(), Error> {
        let Some(fingerprint) = fingerprint_of_certificate(end_entity) else {
            // Not a certificate with a P-256 key: trusted by nothing.
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        if (self.trust)(&fingerprint) {
            Ok(())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn tls13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if dss.scheme != SignatureScheme::ECDSA_NISTP256_SHA256 {
            return Err(Error::PeerMisbehaved(
                rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme,
            ));
        }
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }
}

impl ClientCertVerifier for PinVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is never negotiated".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is never negotiated".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

fn certificate_and_key(
    identity: &Identity,
) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    let cert = CertificateDer::from(identity.self_signed_certificate());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.to_pkcs8_der()));
    (vec![cert], key)
}

/// The host's config for one connection that negotiates `alpn`, admitting keys `trust` accepts.
pub fn server_config(
    identity: &Identity,
    alpn: &[u8],
    trust: TrustFn,
) -> Result<ServerConfig, Error> {
    let (certs, key) = certificate_and_key(identity);
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(PinVerifier::new(trust)))
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![alpn.to_vec()];
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(config)
}

/// A device's config: dials with `alpn`, presents `identity`, trusts only a host whose key is
/// `host` (or any host for `None`, as a device does on its first pairing connection, whose proof
/// then binds the key it saw).
pub fn client_config(
    identity: &Identity,
    alpn: &[u8],
    host: Option<Fingerprint>,
) -> Result<ClientConfig, Error> {
    let (certs, key) = certificate_and_key(identity);
    let trust: TrustFn = Arc::new(move |fp| {
        host.is_none_or(|want| sill_protocol::pairing::constant_time_eq(fp, &want))
    });
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier::new(trust)))
        .with_client_auth_cert(certs, key)?;
    config.alpn_protocols = vec![alpn.to_vec()];
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;
    Ok(config)
}

/// The server name every device sends.
pub fn server_name() -> ServerName<'static> {
    ServerName::try_from(sill_protocol::TLS_SERVER_NAME).expect("\"sill\" is a valid DNS name")
}

/// The peer's key fingerprint on an established connection.
pub fn peer_fingerprint(certs: Option<&[CertificateDer<'_>]>) -> Option<Fingerprint> {
    certs?.first().and_then(|c| fingerprint_of_certificate(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::{LazyConfigAcceptor, TlsConnector};

    async fn handshake(
        host_trusts_device: bool,
        device_pins_host: bool,
    ) -> Result<(Fingerprint, Vec<u8>), String> {
        let host = Identity::generate();
        let device = Identity::generate();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let host_for_task = host.clone();
        let device_fp = *device.fingerprint();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let start = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp)
                .await
                .map_err(|e| e.to_string())?;
            let alpn: Vec<u8> = start
                .client_hello()
                .alpn()
                .and_then(|mut a| a.next())
                .unwrap_or_default()
                .to_vec();
            let trust: TrustFn = Arc::new(move |fp| host_trusts_device && *fp == device_fp);
            let config = server_config(&host_for_task, &alpn, trust).unwrap();
            let mut tls = start
                .into_stream(Arc::new(config))
                .await
                .map_err(|e| e.to_string())?;
            let seen = peer_fingerprint(tls.get_ref().1.peer_certificates()).unwrap();
            let negotiated = tls.get_ref().1.alpn_protocol().unwrap().to_vec();
            tls.write_all(b"hi").await.unwrap();
            tls.flush().await.unwrap();
            Ok::<_, String>((seen, negotiated))
        });
        let pin = if device_pins_host {
            Some(*host.fingerprint())
        } else {
            Some([0; 32])
        };
        let config = client_config(&device, sill_protocol::ALPN_SESSION, pin).unwrap();
        let tcp = TcpStream::connect(addr).await.unwrap();
        let client = TlsConnector::from(Arc::new(config))
            .connect(server_name(), tcp)
            .await;
        if let Ok(mut tls) = client {
            let mut buf = [0u8; 2];
            let _ = tls.read_exact(&mut buf).await;
        }
        server.await.unwrap()
    }

    #[tokio::test]
    async fn mutual_pinning() {
        let (seen, alpn) = handshake(true, true).await.unwrap();
        assert_eq!(alpn, sill_protocol::ALPN_SESSION);
        assert_ne!(seen, [0; 32]);
        assert!(
            handshake(false, true).await.is_err(),
            "host refuses an unknown key"
        );
        assert!(
            handshake(true, false).await.is_err(),
            "device refuses a host with another key"
        );
    }
}
