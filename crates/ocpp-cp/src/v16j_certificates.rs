//! OCPP 1.6J security-extension certificate store — the root certificates a CSMS
//! installs with `InstallCertificate`, and the Charge Point's own certificate
//! delivered by `CertificateSigned` (security whitepaper edition 2, use cases
//! A02, A03, M03, M04, M05).
//!
//! Two kinds of certificate live here, and the whitepaper keeps them apart:
//!
//! - **Root / CA certificates** (`CentralSystemRootCertificate`,
//!   `ManufacturerRootCertificate`) installed by `InstallCertificate`, listed by
//!   `GetInstalledCertificateIds` and removed by `DeleteCertificate`. Unlike the
//!   OCPP 2.0.1 [`V201CertificateStore`](crate::v201_certificate_store::V201CertificateStore)
//!   (one anchor per use), 1.6J allows **several** certificates of one type
//!   (M05 remark: "It is allowed to have multiple certificates of the same type
//!   installed"), bounded by the `CertificateStoreMaxLength` configuration key
//!   (M05.FR.03).
//! - **The Charge Point's own certificate** — the CA-signed chain a
//!   `CertificateSigned` delivers after a `SignCertificate` CSR. It is held
//!   apart from the roots and can never be removed by `DeleteCertificate`
//!   (M04.FR.05).
//!
//! # No PKI
//!
//! Like the 2.0.1 side, the simulator does **no X.509 parsing, no signature or
//! chain verification and no validity-period check**. A certificate is judged
//! on its PEM armor alone ([`check_certificate_pem`]): a well-formed
//! `-----BEGIN CERTIFICATE-----` block with a base64 body. The three hash fields
//! of a [`CertificateHashData`] are therefore a deterministic placeholder digest
//! of the PEM (FNV-1a, the same derivation the 2.0.1 simulator uses), not the
//! RFC 6960 issuer-name / issuer-key hashes and serial number a real station
//! reports. The placeholder is stable, so a hash returned by
//! `GetInstalledCertificateIds` round-trips to a `DeleteCertificate` of the same
//! certificate.
//!
//! The store is interior-mutable behind a [`RwLock`], so one
//! `Arc<V16jCertificateStore>` is shared by the charge point's tasks.

use ocpp_types::v16j::{
    CertificateHashData, CertificateSignedStatus, CertificateUse, DeleteCertificateStatus,
    HashAlgorithmType, InstallCertificateStatus,
};
use tokio::sync::RwLock;

/// Default for the read-only `CertificateStoreMaxLength` configuration key
/// (security whitepaper §7.4): how many root/CA certificates the station holds.
pub const DEFAULT_CERTIFICATE_STORE_MAX_LENGTH: usize = 10;

/// Default for the read-only `CertificateSignedMaxChainSize` configuration key
/// (§7.3): the largest `certificateChain` a `CertificateSigned` may carry. The
/// whitepaper caps the key itself at 10 000 characters, which is also the
/// schema's `maxLength` for the field.
pub const DEFAULT_CERTIFICATE_SIGNED_MAX_CHAIN_SIZE: usize = 10_000;

const PEM_BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const PEM_END: &str = "-----END CERTIFICATE-----";

/// What a string is, judged as a PEM-encoded X.509 certificate (chain). The
/// judgement is on armor and base64 alphabet only — see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PemCheck {
    /// Not a certificate PEM: empty, no or unbalanced `BEGIN/END CERTIFICATE`
    /// armor, a different PEM label (a CSR or a private key), or a body with
    /// characters outside the base64 alphabet.
    NotACertificate,
    /// Correctly armored, but a block between the markers has no body.
    EmptyBody,
    /// One or more well-formed certificate blocks (a chain has several).
    Certificates(usize),
}

/// Judge `pem` as a PEM-encoded certificate (chain). Pure, never panics on any
/// input: it only walks the lines of an untrusted string.
#[must_use]
pub fn check_certificate_pem(pem: &str) -> PemCheck {
    let mut blocks = 0usize;
    let mut in_block = false;
    let mut body_len = 0usize;
    let mut empty_body = false;

    for line in pem.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line == PEM_BEGIN {
            if in_block {
                return PemCheck::NotACertificate;
            }
            in_block = true;
            body_len = 0;
        } else if line == PEM_END {
            if !in_block {
                return PemCheck::NotACertificate;
            }
            in_block = false;
            if body_len == 0 {
                empty_body = true;
            }
            blocks += 1;
        } else if in_block {
            if !line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            {
                return PemCheck::NotACertificate;
            }
            body_len += line.len();
        } else if line.starts_with("-----") {
            // A different PEM block (CERTIFICATE REQUEST, PRIVATE KEY, ...).
            return PemCheck::NotACertificate;
        }
        // Free text outside the armor (a bundle's comments) is ignored.
    }

    if in_block || blocks == 0 {
        PemCheck::NotACertificate
    } else if empty_body {
        PemCheck::EmptyBody
    } else {
        PemCheck::Certificates(blocks)
    }
}

/// Decide the answer to a `CertificateSigned.req` (A02.FR.06, A03.FR.06): the
/// chain must be a well-formed certificate PEM no larger than
/// `max_chain_size` (`CertificateSignedMaxChainSize`). Pure.
#[must_use]
pub fn certificate_signed_status(
    certificate_chain: &str,
    max_chain_size: usize,
) -> CertificateSignedStatus {
    if certificate_chain.len() > max_chain_size {
        return CertificateSignedStatus::Rejected;
    }
    match check_certificate_pem(certificate_chain) {
        PemCheck::Certificates(_) => CertificateSignedStatus::Accepted,
        PemCheck::NotACertificate | PemCheck::EmptyBody => CertificateSignedStatus::Rejected,
    }
}

/// FNV-1a over `input`, rendered as 16 hex characters (fits every
/// `CertificateHashDataType` bound: `serialNumber` ≤ 40, hashes ≤ 128).
fn stable_hash_hex(input: &str) -> String {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for byte in input.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{hash:016x}")
}

/// The placeholder [`CertificateHashData`] identifying `pem` stored under
/// `scope` (the certificate use, or `"ChargePointCertificate"`). A pure,
/// deterministic function of its inputs, so a hash round-trips between
/// `GetInstalledCertificateIds` and `DeleteCertificate`; re-installing different
/// PEM under the same use changes the hash, as a real certificate hash would.
#[must_use]
pub fn certificate_hash_data(scope: &str, pem: &str) -> CertificateHashData {
    let pem = pem.trim();
    CertificateHashData {
        hash_algorithm: HashAlgorithmType::Sha256,
        issuer_name_hash: stable_hash_hex(&format!("issuer-name|{scope}|{pem}")),
        issuer_key_hash: stable_hash_hex(&format!("issuer-key|{scope}|{pem}")),
        serial_number: stable_hash_hex(&format!("serial|{scope}|{pem}")),
    }
}

/// Scope tag the hash of a [`CertificateUse`] is derived under.
fn use_scope(use_: CertificateUse) -> &'static str {
    match use_ {
        CertificateUse::CentralSystemRootCertificate => "CentralSystemRootCertificate",
        CertificateUse::ManufacturerRootCertificate => "ManufacturerRootCertificate",
    }
}

/// Scope tag the hash of the Charge Point's own certificate is derived under.
pub(crate) const CHARGE_POINT_SCOPE: &str = "ChargePointCertificate";

fn same_hash(a: &CertificateHashData, b: &CertificateHashData) -> bool {
    a.hash_algorithm == b.hash_algorithm
        && a.issuer_name_hash == b.issuer_name_hash
        && a.issuer_key_hash == b.issuer_key_hash
        && a.serial_number == b.serial_number
}

/// The configuration an `InstallCertificate` is decided against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallPolicy {
    /// `CertificateStoreMaxLength`: the store holds at most this many roots.
    pub max_length: usize,
    /// `AdditionalRootCertificateCheck`: when `true` a new
    /// `CentralSystemRootCertificate` must be signed by the one it replaces.
    pub additional_root_check: bool,
}

impl Default for InstallPolicy {
    fn default() -> Self {
        Self {
            max_length: DEFAULT_CERTIFICATE_STORE_MAX_LENGTH,
            additional_root_check: false,
        }
    }
}

/// One installed root/CA certificate.
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledCertificate {
    /// Which trust anchor it serves.
    pub certificate_use: CertificateUse,
    /// The PEM exactly as delivered.
    pub pem: String,
    /// The identifying hash `GetInstalledCertificateIds` reports for it.
    pub hash: CertificateHashData,
}

#[derive(Debug, Default)]
struct Inner {
    /// Installed roots, in installation order.
    roots: Vec<InstalledCertificate>,
    /// The CA-signed chain currently used as the Charge Point certificate.
    charge_point: Option<String>,
}

/// The 1.6J security-extension certificate store. See the module docs.
#[derive(Debug, Default)]
pub struct V16jCertificateStore {
    inner: RwLock<Inner>,
}

impl V16jCertificateStore {
    /// A new, empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Install `pem` as a root of `use_` (M05) and return the
    /// `InstallCertificate.conf` status. The decision and the insert happen
    /// under one write lock, so two racing installs cannot both fit the last
    /// slot.
    ///
    /// - not a certificate PEM → `Rejected` (M05.FR.06);
    /// - armored but with an empty body → `Failed` (the certificate could not
    ///   be installed, M05.FR.04);
    /// - the same certificate already installed under `use_` → `Accepted`,
    ///   idempotently, nothing duplicated;
    /// - a second `CentralSystemRootCertificate` while
    ///   `AdditionalRootCertificateCheck` is on → `Rejected`: the new root would
    ///   have to be signed by the old one (M05.FR.09/10) and the simulator cannot
    ///   verify a signature, so it refuses rather than pretend;
    /// - the store already holds `max_length` certificates → `Rejected`
    ///   (M05.FR.03);
    /// - otherwise stored → `Accepted`.
    pub async fn install(
        &self,
        use_: CertificateUse,
        pem: &str,
        policy: InstallPolicy,
    ) -> InstallCertificateStatus {
        match check_certificate_pem(pem) {
            PemCheck::NotACertificate => return InstallCertificateStatus::Rejected,
            PemCheck::EmptyBody => return InstallCertificateStatus::Failed,
            PemCheck::Certificates(_) => {}
        }
        let hash = certificate_hash_data(use_scope(use_), pem);
        let mut inner = self.inner.write().await;

        if inner
            .roots
            .iter()
            .any(|c| c.certificate_use == use_ && same_hash(&c.hash, &hash))
        {
            return InstallCertificateStatus::Accepted;
        }
        if use_ == CertificateUse::CentralSystemRootCertificate
            && policy.additional_root_check
            && inner
                .roots
                .iter()
                .any(|c| c.certificate_use == CertificateUse::CentralSystemRootCertificate)
        {
            return InstallCertificateStatus::Rejected;
        }
        if inner.roots.len() >= policy.max_length {
            return InstallCertificateStatus::Rejected;
        }
        inner.roots.push(InstalledCertificate {
            certificate_use: use_,
            pem: pem.to_string(),
            hash,
        });
        InstallCertificateStatus::Accepted
    }

    /// The hash data of every certificate installed under `use_`, oldest first
    /// (M03.FR.04). Empty when none is installed.
    pub async fn hashes(&self, use_: CertificateUse) -> Vec<CertificateHashData> {
        self.inner
            .read()
            .await
            .roots
            .iter()
            .filter(|c| c.certificate_use == use_)
            .map(|c| c.hash.clone())
            .collect()
    }

    /// A snapshot of every installed root, oldest first.
    pub async fn installed(&self) -> Vec<InstalledCertificate> {
        self.inner.read().await.roots.clone()
    }

    /// Delete the certificate `hash` names (M04) and return the
    /// `DeleteCertificate.conf` status.
    ///
    /// - a hash naming the Charge Point's own certificate → `Failed`: it cannot
    ///   be deleted through `DeleteCertificate` (M04.FR.05);
    /// - a hash naming nothing installed → `NotFound` (M04.FR.04);
    /// - the **last** `CentralSystemRootCertificate` while the connection to the
    ///   CSMS is TLS (`tls_in_use`) → `Failed`: it is the root validating the
    ///   live connection (M04.FR.06). On a plain `ws://` link no root validates
    ///   the connection, so even the last one may go (the M04 remark only
    ///   advises caution);
    /// - otherwise removed → `Accepted` (M04.FR.02).
    pub async fn delete(
        &self,
        hash: &CertificateHashData,
        tls_in_use: bool,
    ) -> DeleteCertificateStatus {
        let mut inner = self.inner.write().await;

        let Some(index) = inner.roots.iter().position(|c| same_hash(&c.hash, hash)) else {
            let is_charge_point_certificate = inner.charge_point.as_deref().is_some_and(|chain| {
                same_hash(&certificate_hash_data(CHARGE_POINT_SCOPE, chain), hash)
            });
            return if is_charge_point_certificate {
                DeleteCertificateStatus::Failed
            } else {
                DeleteCertificateStatus::NotFound
            };
        };

        let target = inner.roots[index].certificate_use;
        if tls_in_use && target == CertificateUse::CentralSystemRootCertificate {
            let central_roots = inner
                .roots
                .iter()
                .filter(|c| c.certificate_use == CertificateUse::CentralSystemRootCertificate)
                .count();
            if central_roots == 1 {
                return DeleteCertificateStatus::Failed;
            }
        }
        inner.roots.remove(index);
        DeleteCertificateStatus::Accepted
    }

    /// Install `chain` as the Charge Point's own certificate, replacing the
    /// previous one (A02.FR.09: the newest certificate is the one in use).
    /// Returns the chain it replaced.
    pub async fn set_charge_point_certificate(&self, chain: String) -> Option<String> {
        self.inner.write().await.charge_point.replace(chain)
    }

    /// The Charge Point certificate currently installed, if any.
    pub async fn charge_point_certificate(&self) -> Option<String> {
        self.inner.read().await.charge_point.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT_A: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMCMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYTAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";
    const CERT_B: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMDMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYjAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";
    const CSRC: CertificateUse = CertificateUse::CentralSystemRootCertificate;
    const MRC: CertificateUse = CertificateUse::ManufacturerRootCertificate;

    fn policy(max_length: usize, additional_root_check: bool) -> InstallPolicy {
        InstallPolicy {
            max_length,
            additional_root_check,
        }
    }

    #[test]
    fn security_pem_check_judges_armor_and_body() {
        assert_eq!(check_certificate_pem(CERT_A), PemCheck::Certificates(1));
        let chain = format!("{CERT_A}\n{CERT_B}\n");
        assert_eq!(check_certificate_pem(&chain), PemCheck::Certificates(2));
        // Free text around the blocks is ignored.
        let bundle = format!("# my roots\n{CERT_A}\n");
        assert_eq!(check_certificate_pem(&bundle), PemCheck::Certificates(1));

        for bad in [
            "",
            "   \n ",
            "garbage",
            "-----BEGIN CERTIFICATE-----\nMIIB",
            "-----END CERTIFICATE-----",
            "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----",
            "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----",
            "-----BEGIN CERTIFICATE-----\nnot base64 !!\n-----END CERTIFICATE-----",
            "-----BEGIN CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
        ] {
            assert_eq!(
                check_certificate_pem(bad),
                PemCheck::NotACertificate,
                "{bad:?}"
            );
        }
        assert_eq!(
            check_certificate_pem("-----BEGIN CERTIFICATE-----\n\n-----END CERTIFICATE-----"),
            PemCheck::EmptyBody
        );
    }

    #[test]
    fn security_certificate_signed_status_checks_pem_and_size() {
        assert_eq!(
            certificate_signed_status(CERT_A, DEFAULT_CERTIFICATE_SIGNED_MAX_CHAIN_SIZE),
            CertificateSignedStatus::Accepted
        );
        assert_eq!(
            certificate_signed_status("nope", DEFAULT_CERTIFICATE_SIGNED_MAX_CHAIN_SIZE),
            CertificateSignedStatus::Rejected
        );
        assert_eq!(
            certificate_signed_status(CERT_A, CERT_A.len() - 1),
            CertificateSignedStatus::Rejected,
            "a chain over CertificateSignedMaxChainSize is refused"
        );
        assert_eq!(
            certificate_signed_status(CERT_A, CERT_A.len()),
            CertificateSignedStatus::Accepted
        );
    }

    #[test]
    fn security_certificate_hash_is_deterministic_and_scoped() {
        let a = certificate_hash_data("X", CERT_A);
        assert_eq!(a, certificate_hash_data("X", CERT_A));
        assert_ne!(a, certificate_hash_data("X", CERT_B));
        assert_ne!(a, certificate_hash_data("Y", CERT_A));
        assert_eq!(a.hash_algorithm, HashAlgorithmType::Sha256);
        assert!(a.serial_number.len() <= 40 && a.issuer_name_hash.len() <= 128);
    }

    #[tokio::test]
    async fn security_store_installs_several_certificates_of_one_type() {
        let store = V16jCertificateStore::new();
        assert_eq!(
            store.install(CSRC, CERT_A, policy(10, false)).await,
            InstallCertificateStatus::Accepted
        );
        assert_eq!(
            store.install(CSRC, CERT_B, policy(10, false)).await,
            InstallCertificateStatus::Accepted
        );
        assert_eq!(store.hashes(CSRC).await.len(), 2);
        assert!(store.hashes(MRC).await.is_empty(), "scoped to its use");
    }

    #[tokio::test]
    async fn security_store_reinstalling_the_same_certificate_is_idempotent() {
        let store = V16jCertificateStore::new();
        for _ in 0..3 {
            assert_eq!(
                store.install(CSRC, CERT_A, policy(1, false)).await,
                InstallCertificateStatus::Accepted,
                "even a full store accepts a certificate it already holds"
            );
        }
        assert_eq!(store.installed().await.len(), 1);
    }

    #[tokio::test]
    async fn security_store_install_statuses_follow_the_whitepaper() {
        let store = V16jCertificateStore::new();
        assert_eq!(
            store.install(CSRC, "not a pem", policy(10, false)).await,
            InstallCertificateStatus::Rejected,
            "M05.FR.06: an invalid certificate is Rejected"
        );
        assert_eq!(
            store
                .install(
                    CSRC,
                    "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----",
                    policy(10, false)
                )
                .await,
            InstallCertificateStatus::Failed,
            "M05.FR.04: armored but unusable is Failed"
        );
        assert!(store.installed().await.is_empty(), "nothing stored");

        // M05.FR.03: the store is full.
        assert_eq!(
            store.install(CSRC, CERT_A, policy(1, false)).await,
            InstallCertificateStatus::Accepted
        );
        assert_eq!(
            store.install(MRC, CERT_B, policy(1, false)).await,
            InstallCertificateStatus::Rejected
        );
    }

    #[tokio::test]
    async fn security_store_additional_root_check_refuses_a_second_central_root() {
        let store = V16jCertificateStore::new();
        assert_eq!(
            store.install(CSRC, CERT_A, policy(10, true)).await,
            InstallCertificateStatus::Accepted,
            "the first central root has nothing to be signed by"
        );
        assert_eq!(
            store.install(CSRC, CERT_B, policy(10, true)).await,
            InstallCertificateStatus::Rejected,
            "M05.FR.10: not provably signed by the old root"
        );
        assert_eq!(
            store.install(MRC, CERT_B, policy(10, true)).await,
            InstallCertificateStatus::Accepted,
            "the check only concerns CentralSystemRootCertificate"
        );
    }

    #[tokio::test]
    async fn security_store_delete_removes_by_hash_and_reports_not_found() {
        let store = V16jCertificateStore::new();
        store.install(CSRC, CERT_A, policy(10, false)).await;
        store.install(CSRC, CERT_B, policy(10, false)).await;
        let hash_a = store.hashes(CSRC).await[0].clone();

        assert_eq!(
            store.delete(&hash_a, true).await,
            DeleteCertificateStatus::Accepted,
            "two central roots: deleting one is fine even on TLS"
        );
        assert_eq!(store.hashes(CSRC).await.len(), 1);
        assert_eq!(
            store.delete(&hash_a, true).await,
            DeleteCertificateStatus::NotFound,
            "M04.FR.04: already gone"
        );
    }

    #[tokio::test]
    async fn security_store_refuses_to_delete_the_last_central_root_on_tls() {
        let store = V16jCertificateStore::new();
        store.install(CSRC, CERT_A, policy(10, false)).await;
        store.install(MRC, CERT_B, policy(10, false)).await;
        let central = store.hashes(CSRC).await[0].clone();
        let manufacturer = store.hashes(MRC).await[0].clone();

        assert_eq!(
            store.delete(&central, true).await,
            DeleteCertificateStatus::Failed,
            "M04.FR.06: the root validating the live TLS connection"
        );
        assert_eq!(store.hashes(CSRC).await.len(), 1, "still installed");
        assert_eq!(
            store.delete(&manufacturer, true).await,
            DeleteCertificateStatus::Accepted,
            "the last manufacturer root may be deleted (M04 remark)"
        );
        assert_eq!(
            store.delete(&central, false).await,
            DeleteCertificateStatus::Accepted,
            "on a plain link no root validates the connection"
        );
    }

    #[tokio::test]
    async fn security_store_charge_point_certificate_cannot_be_deleted() {
        let store = V16jCertificateStore::new();
        assert_eq!(store.charge_point_certificate().await, None);
        assert_eq!(
            store.set_charge_point_certificate(CERT_A.to_string()).await,
            None
        );
        assert_eq!(
            store.set_charge_point_certificate(CERT_B.to_string()).await,
            Some(CERT_A.to_string()),
            "A02.FR.09: the newest chain replaces the old one"
        );
        let own = certificate_hash_data(CHARGE_POINT_SCOPE, CERT_B);
        assert_eq!(
            store.delete(&own, false).await,
            DeleteCertificateStatus::Failed,
            "M04.FR.05"
        );
        assert_eq!(
            store.charge_point_certificate().await,
            Some(CERT_B.to_string())
        );
    }
}
