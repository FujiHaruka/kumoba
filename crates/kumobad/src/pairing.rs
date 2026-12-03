use crate::host_tls::HostFiles;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{
    CertificateParams, CertificateSigningRequestParams, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv6Addr},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use vstd::prelude::*;

pub const CODE_PREFIX: &str = "kfp1.";
pub const TOKEN_LIFETIME_MS: u64 = 60 * 60 * 1000;
const CLIENT_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const FAILURE_WINDOW: Duration = Duration::from_nanos(WINDOW_NS);
const STORE_FILE: &str = "pairing-tokens.json";
const LOCK_FILE: &str = "pairing.lock";
const DEFAULT_NAME: &str = "kumobad-fleet";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Code {
    pub url: String,
    pub preview_url: Option<String>,
    pub fingerprint: String,
    pub pairing_token: String,
}

pub fn encode(code: &Code) -> String {
    let json = serde_json::to_vec(code).expect("a pairing code serializes");
    format!("{CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
}

#[cfg(test)]
pub fn decode(text: &str) -> Result<Code, String> {
    let encoded = text
        .trim()
        .strip_prefix(CODE_PREFIX)
        .ok_or("a pairing code starts with kfp1.")?;
    let json = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&json).map_err(|error| error.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn fingerprint(cert: &Path) -> Result<String, String> {
    let der = CertificateDer::from_pem_file(cert)
        .map_err(|error| format!("cannot read {}: {error}", cert.display()))?;
    Ok(hex(&sha2::Sha256::digest(der.as_ref())))
}

fn token_hash(token: &str) -> String {
    hex(&sha2::Sha256::digest(token.as_bytes()))
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Store {
    tokens: Vec<Stored>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    sha256: String,
    expires_at_ms: u64,
}

struct Locked {
    state_dir: PathBuf,
    _file: std::fs::File,
}

impl Locked {
    fn take(state_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(state_dir)
            .map_err(|error| format!("cannot create {}: {error}", state_dir.display()))?;
        let path = state_dir.join(LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!(
                "cannot lock {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            _file: file,
        })
    }

    fn load(&self, now_ms: u64) -> Result<Store, String> {
        let path = self.state_dir.join(STORE_FILE);
        let mut store: Store = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("{} is unreadable: {error}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        store.tokens.retain(|stored| stored.expires_at_ms > now_ms);
        Ok(store)
    }

    fn save(&self, store: &Store) -> Result<(), String> {
        let path = self.state_dir.join(STORE_FILE);
        let json = serde_json::to_vec_pretty(store).map_err(|error| error.to_string())?;
        crate::host::write_durably(&path, &json)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    }
}

pub fn now_ms() -> u64 {
    crate::service::now_ms()
}

pub fn issue(state_dir: &Path, now_ms: u64) -> Result<(String, u64), String> {
    let mut random = [0u8; 32];
    crate::preview::getrandom(&mut random).map_err(|error| error.to_string())?;
    let token = URL_SAFE_NO_PAD.encode(random);
    let expires_at_ms = now_ms + TOKEN_LIFETIME_MS;
    let locked = Locked::take(state_dir)?;
    let mut store = locked.load(now_ms)?;
    store.tokens.push(Stored {
        sha256: token_hash(&token),
        expires_at_ms,
    });
    locked.save(&store)?;
    Ok((token, expires_at_ms))
}

pub fn revoke_all(state_dir: &Path) -> Result<(), String> {
    let locked = Locked::take(state_dir)?;
    locked.save(&Store::default())
}

pub enum Redeemed<T> {
    Used(T),
    Unknown,
}

fn redeem<T>(
    state_dir: &Path,
    token: &str,
    now_ms: u64,
    spend: impl FnOnce() -> Result<T, Refusal>,
) -> Result<Redeemed<T>, Refusal> {
    let locked = Locked::take(state_dir).map_err(Refusal::Internal)?;
    let mut store = locked.load(now_ms).map_err(Refusal::Internal)?;
    let presented = token_hash(token);
    let found = store
        .tokens
        .iter()
        .position(|stored| bool::from(stored.sha256.as_bytes().ct_eq(presented.as_bytes())));
    let Some(index) = found else {
        return Ok(Redeemed::Unknown);
    };
    let value = spend()?;
    store.tokens.remove(index);
    locked.save(&store).map_err(Refusal::Internal)?;
    Ok(Redeemed::Used(value))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairRequest {
    pub pairing_token: String,
    pub csr: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paired {
    pub certificate: String,
    pub ca_certificate: String,
    pub token: String,
    pub host_id: String,
    pub name: String,
    pub not_after_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Locked(Duration),
    Token,
    Invalid(String),
    Stale,
    Internal(String),
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

struct Signed {
    certificate: String,
    ca_certificate: String,
    not_after_ms: u64,
}

fn sign(
    files: &HostFiles,
    loaded_ca: &[CertificateDer<'static>],
    csr: &str,
    name: &str,
) -> Result<Signed, Refusal> {
    let csr = CertificateSigningRequestParams::from_pem(csr).map_err(|_| {
        Refusal::Invalid(
            "csr is not a PEM certificate signing request with a valid signature".into(),
        )
    })?;
    let read = |path: PathBuf| {
        std::fs::read_to_string(&path)
            .map_err(|error| Refusal::Internal(format!("cannot read {}: {error}", path.display())))
    };
    let ca_certificate = read(files.client_ca())?;
    let on_disk = CertificateDer::pem_slice_iter(ca_certificate.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| Refusal::Internal(format!("{}: {error}", files.client_ca().display())))?;
    if on_disk != loaded_ca {
        return Err(Refusal::Stale);
    }
    let ca_key = KeyPair::from_pem(&read(files.client_ca_key())?).map_err(|error| {
        Refusal::Internal(format!("{}: {error}", files.client_ca_key().display()))
    })?;
    let issuer = Issuer::from_ca_cert_pem(&ca_certificate, ca_key)
        .map_err(|error| Refusal::Internal(format!("{}: {error}", files.client_ca().display())))?;
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params.use_authority_key_identifier_extension = true;
    (params.not_before, params.not_after) = crate::host_tls::validity(CLIENT_LIFETIME);
    params.serial_number = Some(crate::host_tls::random_serial().map_err(Refusal::Internal)?);
    let not_after_ms = u64::try_from(params.not_after.unix_timestamp())
        .unwrap_or_default()
        .saturating_mul(1000);
    let certificate = params
        .signed_by(&csr.public_key, &issuer)
        .map_err(|error| Refusal::Invalid(format!("cannot sign that key: {error}")))?;
    Ok(Signed {
        certificate: certificate.pem(),
        ca_certificate,
        not_after_ms,
    })
}

pub type Peer = Option<IpAddr>;

fn peer_key(peer: Peer) -> Peer {
    match peer {
        Some(IpAddr::V6(address)) => Some(IpAddr::V6(Ipv6Addr::from(slash64(address.segments())))),
        other => other,
    }
}

struct Failures {
    origin: Instant,
    peers: HashMap<Peer, VecDeque<u64>>,
}

impl Default for Failures {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            peers: HashMap::new(),
        }
    }
}

impl Failures {
    fn since_origin(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.origin).as_nanos()).unwrap_or(u64::MAX)
    }

    fn prune(&mut self, now: u64) {
        self.peers.retain(|_, failures| {
            expire(failures, now);
            !failures.is_empty()
        });
    }

    fn refuse(&mut self, peer: Peer, now: Instant) -> Option<Duration> {
        let now = self.since_origin(now);
        if self.peers.len() >= PRUNE_PEERS {
            self.prune(now);
        }
        if !admits(self.peers.len(), self.peers.contains_key(&peer)) {
            return Some(FAILURE_WINDOW);
        }
        record(self.peers.entry(peer).or_default(), now).map(Duration::from_nanos)
    }
}

verus! {

broadcast use vstd::std_specs::vecdeque::group_vec_dequeue_axioms;

const WINDOW_NS: u64 = 60_000_000_000;
const MAX_FAILURES: usize = 5;
const PRUNE_PEERS: usize = 1024;
const MAX_PEERS: usize = 4096;

spec fn stale(now: u64, failed: u64) -> bool {
    now >= failed && now - failed >= WINDOW_NS
}

spec fn elapsed(now: u64, failed: u64) -> int {
    if now >= failed {
        now - failed
    } else {
        0
    }
}

spec fn expired(failures: Seq<u64>, now: u64) -> Seq<u64>
    decreases failures.len(),
{
    if failures.len() > 0 && stale(now, failures[0]) {
        expired(failures.skip(1), now)
    } else {
        failures
    }
}

spec fn recorded(failures: Seq<u64>, now: u64) -> (Seq<u64>, Option<u64>) {
    let kept = expired(failures, now);
    if kept.len() >= MAX_FAILURES {
        (kept, Some((WINDOW_NS - elapsed(now, kept[0])) as u64))
    } else {
        (kept.push(now), None)
    }
}

spec fn failures_of<K>(table: Map<K, Seq<u64>>, peer: K) -> Seq<u64> {
    if table.contains_key(peer) {
        table[peer]
    } else {
        Seq::empty()
    }
}

spec fn pruned<K>(table: Map<K, Seq<u64>>, now: u64) -> Map<K, Seq<u64>> {
    Map::new(
        table.dom().filter(|peer: K| expired(table[peer], now).len() > 0),
        |peer: K| expired(table[peer], now),
    )
}

spec fn crowded<K>(table: Map<K, Seq<u64>>, now: u64) -> Map<K, Seq<u64>> {
    if table.len() >= PRUNE_PEERS {
        pruned(table, now)
    } else {
        table
    }
}

spec fn refused<K>(table: Map<K, Seq<u64>>, peer: K, now: u64) -> (Map<K, Seq<u64>>, Option<u64>) {
    let table = crowded(table, now);
    if table.len() >= MAX_PEERS && !table.contains_key(peer) {
        (table, Some(WINDOW_NS))
    } else {
        let (failures, wait) = recorded(failures_of(table, peer), now);
        (table.insert(peer, failures), wait)
    }
}

spec fn bounded<K>(table: Map<K, Seq<u64>>) -> bool {
    &&& table.len() <= MAX_PEERS
    &&& forall|peer: K| #[trigger] table.contains_key(peer) ==> 1 <= table[peer].len() <= MAX_FAILURES
}

spec fn count(failures: Seq<u64>, counted: spec_fn(u64) -> bool) -> nat
    decreases failures.len(),
{
    if failures.len() == 0 {
        0
    } else {
        (if counted(failures[0]) { 1nat } else { 0nat }) + count(failures.skip(1), counted)
    }
}

spec fn live(now: u64) -> spec_fn(u64) -> bool {
    |failed: u64| !stale(now, failed)
}

spec fn within(from: u64) -> spec_fn(u64) -> bool {
    |failed: u64| from <= failed && failed < from + WINDOW_NS
}

spec fn run<K>(table: Map<K, Seq<u64>>, calls: Seq<(K, u64)>) -> Map<K, Seq<u64>>
    decreases calls.len(),
{
    if calls.len() == 0 {
        table
    } else {
        refused(run(table, calls.drop_last()), calls.last().0, calls.last().1).0
    }
}

spec fn answered_403<K>(table: Map<K, Seq<u64>>, calls: Seq<(K, u64)>, peer: K) -> nat
    decreases calls.len(),
{
    if calls.len() == 0 {
        0
    } else {
        let before = run(table, calls.drop_last());
        let (call, at) = calls.last();
        answered_403(table, calls.drop_last(), peer) + if call == peer && refused(before, call, at).1 is None {
            1nat
        } else {
            0nat
        }
    }
}

proof fn count_at_most_len(failures: Seq<u64>, counted: spec_fn(u64) -> bool)
    ensures
        count(failures, counted) <= failures.len(),
    decreases failures.len(),
{
    if failures.len() > 0 {
        count_at_most_len(failures.skip(1), counted);
    }
}

proof fn count_push(failures: Seq<u64>, failed: u64, counted: spec_fn(u64) -> bool)
    ensures
        count(failures.push(failed), counted) == count(failures, counted) + if counted(failed) { 1nat } else { 0nat },
    decreases failures.len(),
{
    if failures.len() == 0 {
        assert(failures.push(failed).skip(1) =~= Seq::<u64>::empty());
        assert(failures.push(failed)[0] == failed);
        assert(count(Seq::<u64>::empty(), counted) == 0);
    } else {
        assert(failures.push(failed).skip(1) =~= failures.skip(1).push(failed));
        assert(failures.push(failed)[0] == failures[0]);
        count_push(failures.skip(1), failed, counted);
    }
}

proof fn expiring_keeps_live_failures(failures: Seq<u64>, now: u64, counted: spec_fn(u64) -> bool)
    requires
        forall|failed: u64| #[trigger] counted(failed) ==> !stale(now, failed),
    ensures
        count(expired(failures, now), counted) == count(failures, counted),
        expired(failures, now).len() <= failures.len(),
        expired(failures, now).len() > 0 ==> !stale(now, expired(failures, now)[0]),
    decreases failures.len(),
{
    if failures.len() > 0 && stale(now, failures[0]) {
        expiring_keeps_live_failures(failures.skip(1), now, counted);
    }
}

proof fn live_failures_are_live(now: u64)
    ensures
        forall|failed: u64| #[trigger] live(now)(failed) ==> !stale(now, failed),
{
}

proof fn window_failures_are_live(from: u64, now: u64)
    requires
        within(from)(now),
    ensures
        forall|failed: u64| #[trigger] within(from)(failed) ==> !stale(now, failed),
{
}

proof fn crowding_keeps_live_failures<K>(table: Map<K, Seq<u64>>, now: u64, peer: K, counted: spec_fn(u64) -> bool)
    requires
        forall|failed: u64| #[trigger] counted(failed) ==> !stale(now, failed),
    ensures
        count(failures_of(crowded(table, now), peer), counted) == count(failures_of(table, peer), counted),
{
    expiring_keeps_live_failures(failures_of(table, peer), now, counted);
    if table.len() >= PRUNE_PEERS && table.contains_key(peer) && !crowded(table, now).contains_key(peer) {
        assert(expired(table[peer], now).len() == 0);
        assert(count(Seq::<u64>::empty(), counted) == 0);
    }
}

proof fn a_step_keeps_live_failures<K>(table: Map<K, Seq<u64>>, peer: K, now: u64, other: K, counted: spec_fn(u64) -> bool)
    requires
        forall|failed: u64| #[trigger] counted(failed) ==> !stale(now, failed),
    ensures
        count(failures_of(refused(table, peer, now).0, other), counted) >= count(failures_of(table, other), counted),
        refused(table, peer, now).1 is None ==> count(failures_of(refused(table, peer, now).0, peer), counted)
            == count(failures_of(table, peer), counted) + if counted(now) { 1nat } else { 0nat },
{
    let fewer = crowded(table, now);
    crowding_keeps_live_failures(table, now, other, counted);
    crowding_keeps_live_failures(table, now, peer, counted);
    if !(fewer.len() >= MAX_PEERS && !fewer.contains_key(peer)) {
        let kept = expired(failures_of(fewer, peer), now);
        expiring_keeps_live_failures(failures_of(fewer, peer), now, counted);
        if kept.len() < MAX_FAILURES {
            count_push(kept, now, counted);
        }
    }
}

proof fn five_live_failures_lock_the_peer<K>(table: Map<K, Seq<u64>>, peer: K, now: u64)
    requires
        count(failures_of(table, peer), live(now)) >= MAX_FAILURES,
    ensures
        refused(table, peer, now).1 is Some,
{
    live_failures_are_live(now);
    let fewer = crowded(table, now);
    crowding_keeps_live_failures(table, now, peer, live(now));
    expiring_keeps_live_failures(failures_of(fewer, peer), now, live(now));
    count_at_most_len(expired(failures_of(fewer, peer), now), live(now));
    count_at_most_len(failures_of(fewer, peer), live(now));
}

proof fn the_wait_is_at_most_the_window<K>(table: Map<K, Seq<u64>>, peer: K, now: u64)
    ensures
        refused(table, peer, now).1 matches Some(wait) ==> 1 <= wait <= WINDOW_NS,
{
    live_failures_are_live(now);
    expiring_keeps_live_failures(failures_of(crowded(table, now), peer), now, live(now));
}

proof fn the_table_stays_bounded<K>(table: Map<K, Seq<u64>>, peer: K, now: u64)
    requires
        bounded(table),
    ensures
        bounded(refused(table, peer, now).0),
{
    live_failures_are_live(now);
    let fewer = crowded(table, now);
    if table.len() >= PRUNE_PEERS {
        assert(fewer.dom().subset_of(table.dom()));
        vstd::set_lib::lemma_len_subset(fewer.dom(), table.dom());
        assert forall|other: K| #[trigger] fewer.contains_key(other) implies 1 <= fewer[other].len() <= MAX_FAILURES by {
            expiring_keeps_live_failures(table[other], now, live(now));
        }
    }
    if !(fewer.len() >= MAX_PEERS && !fewer.contains_key(peer)) {
        expiring_keeps_live_failures(failures_of(fewer, peer), now, live(now));
        let after = refused(table, peer, now).0;
        assert(after.dom() =~= fewer.dom().insert(peer));
    }
}

proof fn a_peer_gets_at_most_five_403s_a_minute<K>(table: Map<K, Seq<u64>>, calls: Seq<(K, u64)>, peer: K, from: u64)
    requires
        bounded(table),
        forall|i: int| 0 <= i < calls.len() ==> #[trigger] within(from)(calls[i].1),
    ensures
        bounded(run(table, calls)),
        count(failures_of(run(table, calls), peer), within(from)) >= count(failures_of(table, peer), within(from))
            + answered_403(table, calls, peer),
        answered_403(table, calls, peer) <= MAX_FAILURES,
    decreases calls.len(),
{
    if calls.len() > 0 {
        let earlier = calls.drop_last();
        assert forall|i: int| 0 <= i < earlier.len() implies #[trigger] within(from)(earlier[i].1) by {
            assert(earlier[i] == calls[i]);
        }
        a_peer_gets_at_most_five_403s_a_minute(table, earlier, peer, from);
        let (call, at) = calls.last();
        assert(within(from)(calls[calls.len() - 1].1));
        let before = run(table, earlier);
        window_failures_are_live(from, at);
        a_step_keeps_live_failures(before, call, at, peer, within(from));
        the_table_stays_bounded(before, call, at);
    }
    count_at_most_len(failures_of(run(table, calls), peer), within(from));
}

#[allow(clippy::len_zero)]
fn expire(failures: &mut VecDeque<u64>, now: u64)
    ensures
        final(failures)@ == expired(old(failures)@, now),
{
    while failures.len() > 0 && now.saturating_sub(failures[0]) >= WINDOW_NS
        invariant
            expired(failures@, now) == expired(old(failures)@, now),
        decreases failures@.len(),
    {
        assert(failures@.skip(1) =~= failures@.subrange(1, failures@.len() as int));
        failures.pop_front();
    }
}

fn record(failures: &mut VecDeque<u64>, now: u64) -> (wait: Option<u64>)
    ensures
        (final(failures)@, wait) == recorded(old(failures)@, now),
{
    proof {
        live_failures_are_live(now);
        expiring_keeps_live_failures(failures@, now, live(now));
    }
    expire(failures, now);
    if failures.len() >= MAX_FAILURES {
        Some(WINDOW_NS - now.saturating_sub(failures[0]))
    } else {
        failures.push_back(now);
        None
    }
}

fn admits(peers: usize, known: bool) -> (r: bool)
    ensures
        r == !(peers >= MAX_PEERS && !known),
{
    peers < MAX_PEERS || known
}

fn slash64(segments: [u16; 8]) -> (key: [u16; 8])
    ensures
        key@ == segments@.take(4) + seq![0u16, 0u16, 0u16, 0u16],
{
    let key = [segments[0], segments[1], segments[2], segments[3], 0, 0, 0, 0];
    assert(key@ =~= segments@.take(4) + seq![0u16, 0u16, 0u16, 0u16]);
    key
}

proof fn one_key_per_slash64(left: Seq<u16>, right: Seq<u16>)
    requires
        left.len() == 8,
        right.len() == 8,
    ensures
        (left.take(4) + seq![0u16, 0u16, 0u16, 0u16] == right.take(4) + seq![0u16, 0u16, 0u16, 0u16])
            <==> left.take(4) == right.take(4),
{
    let tail = seq![0u16, 0u16, 0u16, 0u16];
    if left.take(4) + tail == right.take(4) + tail {
        assert forall|i: int| 0 <= i < 4 implies left.take(4)[i] == right.take(4)[i] by {
            assert((left.take(4) + tail)[i] == (right.take(4) + tail)[i]);
        }
        assert(left.take(4) =~= right.take(4));
    }
}

}

pub struct Pairing {
    files: HostFiles,
    state_dir: PathBuf,
    tls: Arc<crate::tls::Tls>,
    failures: Mutex<Failures>,
}

impl Pairing {
    pub fn new(files: HostFiles, state_dir: PathBuf, tls: Arc<crate::tls::Tls>) -> Self {
        Self {
            files,
            state_dir,
            tls,
            failures: Mutex::new(Failures::default()),
        }
    }

    fn refuse(&self, peer: Peer, now: Instant) -> Option<Duration> {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refuse(peer_key(peer), now)
    }

    pub fn pair(
        &self,
        request: &PairRequest,
        token: &[u8],
        host_id: &str,
        peer: Peer,
        now: Instant,
        now_ms: u64,
    ) -> Result<Paired, Refusal> {
        let name = request.name.as_deref().unwrap_or(DEFAULT_NAME);
        if !valid_name(name) {
            return Err(Refusal::Invalid(
                "name must be 1 to 64 letters, digits, `-`, `_` or `.`".into(),
            ));
        }
        let token = String::from_utf8(token.to_vec())
            .map_err(|_| Refusal::Internal("the bearer token is not text".into()))?;
        let loaded_ca = self.tls.acceptors().client_ca;
        match redeem(&self.state_dir, &request.pairing_token, now_ms, || {
            sign(&self.files, &loaded_ca, &request.csr, name)
        })? {
            Redeemed::Unknown => match self.refuse(peer, now) {
                Some(wait) => Err(Refusal::Locked(wait)),
                None => Err(Refusal::Token),
            },
            Redeemed::Used(signed) => Ok(Paired {
                certificate: signed.certificate,
                ca_certificate: signed.ca_certificate,
                token,
                host_id: host_id.to_string(),
                name: name.to_string(),
                not_after_ms: signed.not_after_ms,
            }),
        }
    }
}

#[cfg(test)]
pub mod testing {
    use rcgen::{CertificateParams, KeyPair};

    pub fn csr(name: &str) -> (String, KeyPair) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        let csr = params.serialize_request(&key).unwrap();
        (csr.pem().unwrap(), key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (tempfile::TempDir, HostFiles, PathBuf, Pairing) {
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        crate::host_tls::init(&files, &["box".into()], &[], false).unwrap();
        let state = home.path().join("state");
        let tls = Arc::new(crate::tls::Tls::open(files.tls_files()).unwrap());
        let pairing = Pairing::new(files.clone(), state.clone(), tls);
        (home, files, state, pairing)
    }

    fn request(token: &str, csr: &str) -> PairRequest {
        PairRequest {
            pairing_token: token.into(),
            csr: csr.into(),
            name: Some("fleet-a".into()),
        }
    }

    const BEARER: &[u8] = b"0123456789abcdef0123456789abcdef";
    const PEER: Peer = Some(IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 7)));

    #[test]
    fn a_code_round_trips_and_names_the_certificate_it_pins() {
        let (_home, files, _, _) = host();
        let code = Code {
            url: "https://box:7788".into(),
            preview_url: Some("https://box:7789".into()),
            fingerprint: fingerprint(&files.server_cert()).unwrap(),
            pairing_token: "t".into(),
        };
        let text = encode(&code);
        assert!(text.starts_with("kfp1."));
        assert!(!text.contains(['+', '/', '=']));
        assert_eq!(decode(&text), Ok(code.clone()));
        assert_eq!(code.fingerprint.len(), 64);
        assert!(decode("kfp2.e30").is_err());
    }

    #[test]
    fn a_token_pairs_once_and_the_store_keeps_only_its_hash() {
        let (_home, _files, state, pairing) = host();
        let now = now_ms();
        let (token, expires) = issue(&state, now).unwrap();
        assert_eq!(expires, now + 3_600_000);
        let stored = std::fs::read_to_string(state.join(STORE_FILE)).unwrap();
        assert!(!stored.contains(&token), "{stored}");
        assert!(stored.contains(&token_hash(&token)));
        let (csr, _) = testing::csr("ignored");
        let paired = pairing
            .pair(
                &request(&token, &csr),
                BEARER,
                "h1",
                PEER,
                Instant::now(),
                now,
            )
            .unwrap();
        assert_eq!(paired.token.as_bytes(), BEARER);
        assert_eq!(
            (paired.host_id.as_str(), paired.name.as_str()),
            ("h1", "fleet-a")
        );
        assert!(paired.certificate.contains("BEGIN CERTIFICATE"));
        let replay = pairing.pair(
            &request(&token, &csr),
            BEARER,
            "h1",
            PEER,
            Instant::now(),
            now,
        );
        assert_eq!(replay, Err(Refusal::Token));
    }

    #[test]
    fn an_expired_token_is_refused() {
        let (_home, _files, state, pairing) = host();
        let issued = now_ms();
        let (token, expires) = issue(&state, issued).unwrap();
        let (csr, _) = testing::csr("x");
        let late = pairing.pair(
            &request(&token, &csr),
            BEARER,
            "h",
            PEER,
            Instant::now(),
            expires,
        );
        assert_eq!(late, Err(Refusal::Token));
    }

    #[test]
    fn a_bad_csr_leaves_the_token_for_a_retry() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let (csr, _) = testing::csr("x");
        let tampered = {
            use rustls::pki_types::{CertificateSigningRequestDer, pem::PemObject};
            let mut der = CertificateSigningRequestDer::from_pem_slice(csr.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec();
            let last = der.len() - 1;
            der[last] ^= 0x55;
            let body = base64::engine::general_purpose::STANDARD.encode(der);
            let lines: Vec<&str> = body
                .as_bytes()
                .chunks(64)
                .map(|line| std::str::from_utf8(line).unwrap())
                .collect();
            format!(
                "-----BEGIN CERTIFICATE REQUEST-----\n{}\n-----END CERTIFICATE REQUEST-----\n",
                lines.join("\n")
            )
        };
        for bad in ["not pem", tampered.as_str()] {
            let refused = pairing.pair(
                &request(&token, bad),
                BEARER,
                "h",
                PEER,
                Instant::now(),
                now_ms(),
            );
            assert!(matches!(refused, Err(Refusal::Invalid(_))), "{refused:?}");
        }
        let named = PairRequest {
            name: Some("has space".into()),
            ..request(&token, &csr)
        };
        assert!(matches!(
            pairing.pair(&named, BEARER, "h", PEER, Instant::now(), now_ms()),
            Err(Refusal::Invalid(_))
        ));
        assert!(
            pairing
                .pair(
                    &request(&token, &csr),
                    BEARER,
                    "h",
                    PEER,
                    Instant::now(),
                    now_ms()
                )
                .is_ok()
        );
    }

    #[test]
    fn wrong_tokens_are_limited_per_peer_and_never_block_a_valid_one() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let (csr, _) = testing::csr("x");
        let start = Instant::now();
        let guess =
            |peer, at| pairing.pair(&request("guess", &csr), BEARER, "h", peer, at, now_ms());
        for _ in 0..MAX_FAILURES {
            assert_eq!(guess(PEER, start), Err(Refusal::Token));
        }
        assert_eq!(guess(PEER, start), Err(Refusal::Locked(FAILURE_WINDOW)));
        let other = Some(IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 1)));
        assert_eq!(guess(other, start), Err(Refusal::Token));
        assert!(
            pairing
                .pair(&request(&token, &csr), BEARER, "h", PEER, start, now_ms())
                .is_ok(),
            "a locked-out peer with a valid token still pairs"
        );
        assert_eq!(guess(PEER, start + FAILURE_WINDOW), Err(Refusal::Token));
    }

    #[test]
    fn an_ipv6_peer_is_limited_by_its_slash_64() {
        let mut failures = Failures::default();
        let start = Instant::now();
        let address = |last| {
            Some(IpAddr::V6(Ipv6Addr::new(
                0x2001, 0xdb8, 1, 2, 0, 0, 0, last,
            )))
        };
        for last in (0..).take(MAX_FAILURES) {
            assert_eq!(failures.refuse(peer_key(address(last)), start), None);
        }
        assert!(failures.refuse(peer_key(address(999)), start).is_some());
        let elsewhere = Some(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1)));
        assert_eq!(failures.refuse(peer_key(elsewhere), start), None);
    }

    #[test]
    fn the_failure_table_stays_bounded() {
        let mut failures = Failures::default();
        let start = Instant::now();
        let peer = |index: u32| Some(IpAddr::V4(std::net::Ipv4Addr::from(index)));
        for index in (0..).take(MAX_PEERS) {
            assert_eq!(failures.refuse(peer(index), start), None);
        }
        assert!(failures.refuse(peer(u32::MAX), start).is_some());
        assert_eq!(
            failures.refuse(peer(u32::MAX), start + FAILURE_WINDOW),
            None
        );
        assert!(failures.peers.len() <= PRUNE_PEERS);
    }

    #[test]
    fn a_hostile_csr_gets_only_a_client_certificate() {
        use x509_parser::{extensions::ParsedExtension, oid_registry, pem::parse_x509_pem};
        let (_home, files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let key = KeyPair::generate().unwrap();
        let mut params =
            CertificateParams::new(vec!["evil.example".to_string(), "10.0.0.1".to_string()])
                .unwrap();
        params.distinguished_name.push(DnType::CommonName, "root");
        params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::CodeSigning,
            ExtendedKeyUsagePurpose::Any,
        ];
        let csr = params.serialize_request(&key).unwrap().pem().unwrap();
        let parsed = CertificateSigningRequestParams::from_pem(&csr).unwrap();
        assert!(
            matches!(parsed.params.is_ca, IsCa::Ca(_)),
            "the CSR asks for a CA"
        );
        let paired = pairing
            .pair(
                &request(&token, &csr),
                BEARER,
                "h",
                PEER,
                Instant::now(),
                now_ms(),
            )
            .unwrap();
        let (_, pem) = parse_x509_pem(paired.certificate.as_bytes()).unwrap();
        let cert = pem.parse_x509().unwrap();
        assert_eq!(
            cert.subject()
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            "fleet-a"
        );
        let ca_pem = std::fs::read_to_string(files.client_ca()).unwrap();
        let (_, ca) = parse_x509_pem(ca_pem.as_bytes()).unwrap();
        assert_eq!(cert.issuer(), ca.parse_x509().unwrap().subject());
        let mut seen = Vec::new();
        for extension in cert.extensions() {
            seen.push(extension.oid.to_id_string());
            match extension.parsed_extension() {
                ParsedExtension::BasicConstraints(constraints) => assert!(!constraints.ca),
                ParsedExtension::KeyUsage(usage) => {
                    assert!(usage.digital_signature());
                    assert!(!usage.key_cert_sign() && !usage.crl_sign());
                }
                ParsedExtension::ExtendedKeyUsage(usage) => {
                    assert!(usage.client_auth);
                    assert!(!usage.server_auth && !usage.code_signing && !usage.any);
                    assert!(usage.other.is_empty());
                }
                ParsedExtension::SubjectAlternativeName(_) => panic!("the CSR's SANs were copied"),
                ParsedExtension::AuthorityKeyIdentifier(_)
                | ParsedExtension::SubjectKeyIdentifier(_) => {}
                other => panic!("unexpected extension {other:?}"),
            }
        }
        assert!(
            seen.contains(&oid_registry::OID_X509_EXT_BASIC_CONSTRAINTS.to_id_string()),
            "{seen:?}"
        );
        assert!(
            seen.contains(&oid_registry::OID_X509_EXT_EXTENDED_KEY_USAGE.to_id_string()),
            "{seen:?}"
        );
    }

    #[test]
    fn concurrent_redemptions_of_one_token_pair_once() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        let pairing = Arc::new(pairing);
        let results: Vec<_> = (0..8)
            .map(|_| {
                let (pairing, token) = (pairing.clone(), token.clone());
                std::thread::spawn(move || {
                    let (csr, _) = testing::csr("x");
                    pairing
                        .pair(
                            &request(&token, &csr),
                            BEARER,
                            "h",
                            PEER,
                            Instant::now(),
                            now_ms(),
                        )
                        .is_ok()
                })
            })
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|paired| **paired).count(), 1);
    }

    #[test]
    fn revoking_drops_every_outstanding_token() {
        let (_home, _files, state, pairing) = host();
        let (token, _) = issue(&state, now_ms()).unwrap();
        revoke_all(&state).unwrap();
        let (csr, _) = testing::csr("x");
        assert_eq!(
            pairing.pair(
                &request(&token, &csr),
                BEARER,
                "h",
                PEER,
                Instant::now(),
                now_ms()
            ),
            Err(Refusal::Token)
        );
    }
}

#[cfg(test)]
mod listener_tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper_util::rt::TokioIo;
    use rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
    };
    use std::{collections::HashMap, ffi::OsString, net::SocketAddr, sync::Arc};

    struct Host {
        _daemon: crate::testing::Daemon,
        home: tempfile::TempDir,
        files: HostFiles,
        api: SocketAddr,
        preview: SocketAddr,
        socket: PathBuf,
        service: Arc<crate::service::Service>,
        tls: Arc<crate::tls::Tls>,
    }

    async fn running_host() -> Host {
        let daemon = crate::testing::Daemon::new();
        let service = daemon.service(daemon.runtime().await).await;
        let home = tempfile::tempdir().unwrap();
        let files = HostFiles::in_home(home.path());
        crate::host_tls::init(&files, &["localhost".into()], &[], false).unwrap();
        let socket = home.path().join("kumobad.sock");
        let env: HashMap<&str, OsString> = HashMap::from([
            ("KUMOBAD_LISTEN", "127.0.0.1:0".into()),
            ("KUMOBAD_PREVIEW_LISTEN", "127.0.0.1:0".into()),
            ("KUMOBAD_SOCKET", socket.clone().into()),
        ]);
        let network = crate::listen::network(
            &crate::listen::KUMOBAD,
            |name| env.get(name).cloned(),
            home.path(),
        )
        .unwrap();
        let prepared = crate::listen::prepare(network).unwrap();
        let tls = prepared.tls().unwrap();
        let listening = prepared.bind().await.unwrap();
        assert!(listening.pairing);
        assert_eq!(listening.tls, Some("mutual"));
        let [api, preview] = listening.addresses().map(Option::unwrap);
        service.set_pairing(Pairing::new(
            files.clone(),
            home.path().join("state"),
            tls.clone(),
        ));
        let _serving = listening.serve(
            Arc::new(crate::http::Api {
                service: service.clone(),
                tokens: Arc::new(crate::tokens::Tokens::fixed(b"token")),
            }),
            crate::listen::Limits::default(),
        );
        Host {
            _daemon: daemon,
            home,
            files,
            api,
            preview,
            socket,
            service,
            tls,
        }
    }

    impl Host {
        fn client(&self, identity: Option<(&str, &str)>) -> Arc<ClientConfig> {
            let served = std::fs::read_to_string(self.files.server_cert()).unwrap();
            Self::trusting(&served, identity)
        }

        fn trusting(served: &str, identity: Option<(&str, &str)>) -> Arc<ClientConfig> {
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from_pem_slice(served.as_bytes()).unwrap())
                .unwrap();
            let builder = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots);
            let mut config = match identity {
                Some((chain, key)) => builder
                    .with_client_auth_cert(
                        CertificateDer::pem_slice_iter(chain.as_bytes())
                            .collect::<Result<_, _>>()
                            .unwrap(),
                        PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
                    )
                    .unwrap(),
                None => builder.with_no_client_auth(),
            };
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(config)
        }

        fn code(&self) -> Code {
            self.code_issued_at(now_ms())
        }

        fn code_issued_at(&self, issued_ms: u64) -> Code {
            let state = self.home.path().join("state");
            let (token, _) = issue(&state, issued_ms).unwrap();
            let text = encode(&Code {
                url: format!("https://localhost:{}", self.api.port()),
                preview_url: None,
                fingerprint: fingerprint(&self.files.server_cert()).unwrap(),
                pairing_token: token,
            });
            decode(&text).unwrap()
        }
    }

    struct Reply {
        status: u16,
        retry_after: Option<String>,
        body: serde_json::Value,
        closes: bool,
    }

    async fn send<S>(
        stream: S,
        method: &str,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
        tokio::spawn(connection);
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = sender
            .send_request(
                request
                    .body(Full::new(Bytes::from(body.to_string())))
                    .unwrap(),
            )
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let retry_after = header(hyper::header::RETRY_AFTER);
        let closes = header(hyper::header::CONNECTION).as_deref() == Some("close");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Ok(Reply {
            status,
            retry_after,
            body: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            closes,
        })
    }

    async fn tls(
        address: SocketAddr,
        config: Arc<ClientConfig>,
    ) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String> {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        tokio_rustls::TlsConnector::from(config)
            .connect(ServerName::try_from("localhost").unwrap(), stream)
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(
        address: SocketAddr,
        config: Arc<ClientConfig>,
        method: &str,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<Reply, String> {
        let stream = tls(address, config).await?;
        send(stream, method, path, body, headers).await
    }

    const BEARER: (&str, &str) = ("authorization", "Bearer token");

    fn pair_body(token: &str, csr: &str) -> String {
        serde_json::json!({"pairingToken": token, "csr": csr, "name": "fleet-a"}).to_string()
    }

    #[tokio::test]
    async fn without_a_client_certificate_a_connection_may_only_pair() {
        let host = running_host().await;
        let anonymous = host.client(None);
        let link = host
            .service
            .preview_key
            .sign(&crate::preview::PreviewClaims {
                sandbox_id: "missing".into(),
                port: 8080,
                exp_ms: now_ms() + 60_000,
                host_view: false,
                view: false,
                access: crate::preview::Access::default(),
            });
        let preview_path = format!("/v1/preview/{link}/");
        let upgrade = [
            ("connection", "upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            BEARER,
        ];
        for (method, path, headers) in [
            ("GET", "/healthz", &[][..]),
            ("GET", "/v1/images", &[BEARER][..]),
            ("GET", "/v1/info", &[BEARER][..]),
            ("POST", "/v1/sandboxes", &[BEARER][..]),
            ("GET", preview_path.as_str(), &[][..]),
            ("GET", "/v1/sandboxes/missing/shell", &upgrade[..]),
            ("GET", "/v1/pair", &[][..]),
            ("PUT", "/v1/pair", &[][..]),
            ("POST", "/v1/pair/", &[][..]),
        ] {
            let reply = call(host.api, anonymous.clone(), method, path, "{}", headers)
                .await
                .unwrap();
            assert_eq!(reply.status, 403, "{method} {path}: {}", reply.body);
            assert!(
                reply.body["message"]
                    .as_str()
                    .unwrap()
                    .contains("only call POST /v1/pair"),
                "{method} {path}: {}",
                reply.body
            );
            assert!(reply.closes, "{method} {path} kept the connection");
        }
        let (csr, _) = testing::csr("x");
        let guess = call(
            host.api,
            anonymous.clone(),
            "POST",
            "/v1/pair",
            &pair_body("guess", &csr),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            (guess.status, guess.body["error"].as_str()),
            (403, Some("forbidden"))
        );
        assert!(guess.closes);
        let preview = call(host.preview, anonymous, "GET", "/healthz", "", &[])
            .await
            .unwrap();
        assert_eq!(preview.status, 200);
    }

    #[tokio::test]
    async fn a_pairing_code_pins_the_served_certificate_and_its_token_opens_the_api_once() {
        let host = running_host().await;
        let code = host.code();
        let anonymous = host.client(None);
        let stream = tls(host.api, anonymous.clone()).await.unwrap();
        let served = stream.get_ref().1.peer_certificates().unwrap()[0].clone();
        assert_eq!(
            hex(&sha2::Sha256::digest(served.as_ref())),
            code.fingerprint
        );
        let (csr, key) = testing::csr("fleet");
        let paired = send(
            stream,
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &csr),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(paired.status, 200, "{}", paired.body);
        assert!(paired.closes);
        assert_eq!(paired.body["token"], "token");
        assert_eq!(paired.body["hostId"], host.service.host_id());
        assert_eq!(
            paired.body["caCertificate"],
            std::fs::read_to_string(host.files.client_ca()).unwrap()
        );
        let certificate = paired.body["certificate"].as_str().unwrap().to_string();
        let key = key.serialize_pem();
        let identified = host.client(Some((&certificate, &key)));
        for (headers, status) in [(&[BEARER][..], 200), (&[][..], 401)] {
            let reply = call(
                host.api,
                identified.clone(),
                "GET",
                "/v1/images",
                "",
                headers,
            )
            .await
            .unwrap();
            assert_eq!(reply.status, status, "{}", reply.body);
        }
        let stale = host.code_issued_at(now_ms() - TOKEN_LIFETIME_MS);
        let (fresh, _) = testing::csr("fleet");
        let expired = call(
            host.api,
            anonymous.clone(),
            "POST",
            "/v1/pair",
            &pair_body(&stale.pairing_token, &fresh),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(expired.status, 403, "{}", expired.body);
        let (again, _) = testing::csr("fleet");
        let replay = call(
            host.api,
            anonymous,
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &again),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(replay.status, 403, "{}", replay.body);
    }

    #[tokio::test]
    async fn certificates_the_host_ca_did_not_issue_fail_the_handshake() {
        let host = running_host().await;
        let code = host.code();
        let (csr, leaf_key) = testing::csr("fleet");
        let paired = call(
            host.api,
            host.client(None),
            "POST",
            "/v1/pair",
            &pair_body(&code.pairing_token, &csr),
            &[],
        )
        .await
        .unwrap();
        let leaf = paired.body["certificate"].as_str().unwrap().to_string();
        let leaf_key_pem = leaf_key.serialize_pem();
        let issued = host.client(Some((&leaf, &leaf_key_pem)));
        let control = call(host.api, issued, "GET", "/v1/images", "", &[BEARER])
            .await
            .unwrap();
        assert_eq!(
            control.status, 200,
            "the issued certificate itself must work"
        );

        let stranger = crate::tls::testing::Authority::new("another CA").client();
        let foreign = host.client(Some((&stranger.pem, &stranger.key_pem)));
        let refused = call(host.api, foreign, "GET", "/v1/images", "", &[BEARER]).await;
        assert!(
            refused.is_err(),
            "a certificate from another CA was let in, as an anonymous pairing connection or otherwise"
        );

        let issuer = Issuer::from_ca_cert_pem(&leaf, leaf_key).unwrap();
        let child_key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "child");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let child = params.signed_by(&child_key, &issuer).unwrap();
        let chain = format!("{}{leaf}", child.pem());
        let child_key = child_key.serialize_pem();
        let chained = host.client(Some((&chain, &child_key)));
        let refused = call(host.api, chained, "GET", "/v1/images", "", &[BEARER]).await;
        assert!(
            refused.is_err(),
            "a certificate signed by a paired fleet got in"
        );
    }

    async fn pair_with(host: &Host, token: &str) -> (Reply, String) {
        pair_trusting(
            host,
            &std::fs::read_to_string(host.files.server_cert()).unwrap(),
            token,
        )
        .await
    }

    async fn pair_trusting(host: &Host, served: &str, token: &str) -> (Reply, String) {
        let (csr, key) = testing::csr("fleet");
        let reply = call(
            host.api,
            Host::trusting(served, None),
            "POST",
            "/v1/pair",
            &pair_body(token, &csr),
            &[],
        )
        .await
        .unwrap();
        (reply, key.serialize_pem())
    }

    #[tokio::test]
    async fn a_flood_of_wrong_tokens_never_blocks_a_valid_one() {
        let host = running_host().await;
        let code = host.code();
        for attempt in 0..20 {
            let (reply, _) = pair_with(&host, "guess").await;
            if attempt < MAX_FAILURES {
                assert_eq!(reply.status, 403, "{}", reply.body);
            } else {
                assert_eq!(
                    (reply.status, reply.body["error"].as_str()),
                    (429, Some("rate_limited"))
                );
                let wait: u64 = reply.retry_after.unwrap().parse().unwrap();
                assert!((1..=60).contains(&wait), "{wait}");
            }
        }
        let (paired, _) = pair_with(&host, &code.pairing_token).await;
        assert_eq!(paired.status, 200, "{}", paired.body);
        let socket = tokio::net::UnixStream::connect(&host.socket).await.unwrap();
        let images = send(socket, "GET", "/v1/images", "", &[BEARER])
            .await
            .unwrap();
        assert_eq!(images.status, 200);
    }

    #[tokio::test]
    async fn a_client_ca_replaced_on_disk_is_not_used_until_kumobad_loads_it() {
        let host = running_host().await;
        let served = std::fs::read_to_string(host.files.server_cert()).unwrap();
        crate::host_tls::init(&host.files, &["localhost".into()], &[], true).unwrap();
        let code = host.code();
        let (stale, _) = pair_trusting(&host, &served, &code.pairing_token).await;
        assert_eq!(stale.status, 503, "{}", stale.body);
        assert!(
            stale.body["message"].as_str().unwrap().contains("SIGHUP"),
            "{}",
            stale.body
        );
        host.tls.reload().unwrap();
        let (paired, key) = pair_with(&host, &code.pairing_token).await;
        assert_eq!(
            paired.status, 200,
            "the refused attempt spent the token: {}",
            paired.body
        );
        let certificate = paired.body["certificate"].as_str().unwrap().to_string();
        let identified = host.client(Some((&certificate, &key)));
        let images = call(host.api, identified, "GET", "/v1/images", "", &[BEARER])
            .await
            .unwrap();
        assert_eq!(images.status, 200);
    }
}
