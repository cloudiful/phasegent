use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    time::Duration,
};
use ureq::tls::{RootCerts, TlsConfig};
use velopack::bundle::Manifest;
use velopack::locator::{LocationContext, VelopackLocator, auto_locate_app_manifest};
use velopack::sources::UpdateSource;
use velopack::{
    UpdateCheck, UpdateInfo, UpdateManager, UpdateOptions, VelopackAsset, VelopackAssetFeed,
};

use crate::{Screen, Workspace};

pub const APP_ID: &str = "PhasegentDesktop";
const REPO_BASE: &str = "https://github.com/cloudiful/phasegent";
const MAX_ENVELOPE_BYTES: u64 = 256 * 1024;
const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ENVELOPE_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, PartialEq, Eq)]
pub enum State {
    Idle,
    Checking,
    Disabled,
    Available,
    Downloading { progress: u8 },
    Ready { confirm: bool, failed: bool },
    DownloadFailed,
    Applying,
    Dismissed,
}

#[derive(Clone)]
pub struct AvailableUpdate {
    pub version: String,
    pub asset: VelopackAsset,
}

#[derive(Clone, Copy)]
pub enum Fail {
    Cache,
    Other,
}

pub enum Reply {
    Checked(Box<Result<Option<AvailableUpdate>, ()>>),
    Progress(u8),
    Downloaded(Result<(), Fail>),
    Applied(Result<(), Fail>),
}

#[derive(Clone)]
pub struct Client {
    public_key: VerifyingKey,
    channel: &'static str,
}

pub fn configured() -> Option<Client> {
    let encoded = option_env!("PHASEGENT_UPDATE_PUBLIC_KEY")?;
    let public_key = parse_public_key(encoded)?;
    Some(Client {
        public_key,
        channel: target_channel()?,
    })
}

fn target_channel() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("win")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("osx")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux")
    } else {
        None
    }
}

fn parse_public_key(encoded: &str) -> Option<VerifyingKey> {
    let bytes = STANDARD.decode(encoded).ok()?;
    if bytes.len() != 32 || STANDARD.encode(&bytes) != encoded {
        return None;
    }
    let array: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&array).ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    schema: u32,
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyPayload {
    schema: u32,
    app: String,
    channel: String,
    mandatory: bool,
    assets: Vec<FeedAsset>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedAsset {
    #[serde(rename = "PackageId")]
    package_id: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "FileName")]
    file_name: String,
    #[serde(rename = "SHA1")]
    sha1: String,
    #[serde(rename = "SHA256")]
    sha256: String,
    #[serde(rename = "Size")]
    size: u64,
    #[serde(rename = "NotesMarkdown", default)]
    notes_markdown: String,
    #[serde(rename = "NotesHtml", default)]
    notes_html: String,
}

struct VerifiedPolicy {
    asset: FeedAsset,
    version: Version,
}

#[derive(Clone)]
struct VerifiedReleaseSource {
    channel: String,
    asset: VelopackAsset,
}

impl UpdateSource for VerifiedReleaseSource {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &Manifest,
        _staged_user_id: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        if channel != self.channel || app.id != APP_ID {
            return Err(velopack::Error::Other(
                "update source channel or application mismatch".into(),
            ));
        }
        Ok(VelopackAssetFeed {
            Assets: vec![self.asset.clone()],
        })
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress_sender: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        if !same_identity(asset, &self.asset) {
            return Err(velopack::Error::InvalidPackage(
                "download does not match the verified package".into(),
            ));
        }
        let feed = feed_asset_from_velopack(&self.asset)
            .map_err(|_| velopack::Error::InvalidPackage("verified package is invalid".into()))?;
        validate_asset(&feed, &self.channel)
            .map_err(|_| velopack::Error::InvalidPackage("verified package is invalid".into()))?;
        download_package(&self.asset, local_file, progress_sender)
    }
}

impl Client {
    pub fn check(&self) -> Result<Option<AvailableUpdate>, ()> {
        let locator = locate(self.channel)?;
        let envelope = fetch_envelope(self.channel)?;
        let policy = verify_envelope(&envelope, &self.public_key, self.channel)?;
        if policy.version <= locator.get_manifest_version() {
            return Ok(None);
        }
        let asset = to_velopack_asset(&policy.asset);
        let (manager, _) = self.manager_for(&asset)?;
        if policy.version <= manager.get_current_version() {
            return Ok(None);
        }
        let info = match manager.check_for_updates() {
            Ok(UpdateCheck::UpdateAvailable(info)) => info,
            _ => return Err(()),
        };
        if info.IsDowngrade
            || info.BaseRelease.is_some()
            || !info.DeltasToTarget.is_empty()
            || info.TargetFullRelease.Version != policy.version.to_string()
            || !same_identity(&info.TargetFullRelease, &asset)
        {
            return Err(());
        }
        validate_asset(
            &feed_asset_from_velopack(&info.TargetFullRelease).map_err(|_| ())?,
            self.channel,
        )?;
        Ok(Some(AvailableUpdate {
            version: policy.version.to_string(),
            asset,
        }))
    }

    pub fn download(
        &self,
        release: &AvailableUpdate,
        progress: Sender<Reply>,
        wake: rune::Waker,
    ) -> Result<(), Fail> {
        let asset = feed_asset_from_velopack(&release.asset).map_err(|_| Fail::Other)?;
        validate_asset(&asset, self.channel).map_err(|_| Fail::Other)?;
        if release.version != asset.version {
            return Err(Fail::Other);
        }
        let (manager, locator) = self.manager_for(&release.asset).map_err(|_| Fail::Other)?;
        let pkg_path = package_path(&locator.get_packages_dir(), &release.asset.FileName)?;
        match fs::symlink_metadata(&pkg_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Fail::Other),
            Ok(metadata) if metadata.is_dir() => return Err(Fail::Other),
            Ok(metadata) if metadata.file_type().is_symlink() => {
                fs::remove_file(&pkg_path).map_err(|_| Fail::Other)?;
            }
            Ok(_) => {
                if verify_cached_file(&pkg_path, &release.asset).map_err(|_| Fail::Cache)? {
                    let _ = progress.send(Reply::Progress(100));
                    return Ok(());
                }
                fs::remove_file(&pkg_path).map_err(|_| Fail::Other)?;
            }
        }
        let partial = pkg_path.with_extension("partial");
        match fs::symlink_metadata(&partial) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Fail::Other),
            Ok(metadata) if metadata.is_dir() => return Err(Fail::Other),
            Ok(_) => {
                fs::remove_file(&partial).map_err(|_| Fail::Other)?;
            }
        }
        let (progress_tx, progress_rx) = mpsc::channel::<i16>();
        let bridge_progress = progress.clone();
        let bridge = std::thread::spawn(move || {
            while let Ok(value) = progress_rx.recv() {
                let _ = bridge_progress.send(Reply::Progress(value.clamp(0, 100) as u8));
                wake();
            }
        });
        let info = UpdateInfo {
            TargetFullRelease: release.asset.clone(),
            BaseRelease: None,
            DeltasToTarget: Vec::new(),
            IsDowngrade: false,
        };
        let result = manager.download_updates(&info, Some(progress_tx));
        let _ = bridge.join();
        result.map_err(|_| Fail::Other)?;
        match verify_cached_file(&pkg_path, &release.asset) {
            Ok(true) => Ok(()),
            _ => {
                let _ = remove_regular_or_link(&pkg_path);
                Err(Fail::Cache)
            }
        }
    }

    pub fn apply(&self, release: &AvailableUpdate) -> Result<(), Fail> {
        let asset = feed_asset_from_velopack(&release.asset).map_err(|_| Fail::Other)?;
        validate_asset(&asset, self.channel).map_err(|_| Fail::Other)?;
        if release.version != asset.version {
            return Err(Fail::Other);
        }
        let (manager, locator) = self.manager_for(&release.asset).map_err(|_| Fail::Other)?;
        let version = Version::parse(&release.asset.Version).map_err(|_| Fail::Other)?;
        if version <= manager.get_current_version() {
            return Err(Fail::Other);
        }
        let pkg_path = package_path(&locator.get_packages_dir(), &release.asset.FileName)?;
        if !verify_cached_file(&pkg_path, &release.asset).map_err(|_| Fail::Cache)? {
            return Err(Fail::Cache);
        }
        manager
            .wait_exit_then_apply_updates(&release.asset, true, true, Vec::<String>::new())
            .map_err(|_| Fail::Other)
    }

    fn manager_for(&self, asset: &VelopackAsset) -> Result<(UpdateManager, VelopackLocator), ()> {
        locate(self.channel)?;
        let source = VerifiedReleaseSource {
            channel: self.channel.to_string(),
            asset: asset.clone(),
        };
        let options = UpdateOptions {
            AllowVersionDowngrade: false,
            ExplicitChannel: Some(self.channel.to_string()),
            MaximumDeltasBeforeFallback: -1,
        };
        let manager = UpdateManager::new(source, Some(options), None).map_err(|_| ())?;
        let locator = locate(self.channel)?;
        Ok((manager, locator))
    }
}

fn locate(expected_channel: &str) -> Result<VelopackLocator, ()> {
    let locator = auto_locate_app_manifest(LocationContext::FromCurrentExe).map_err(|_| ())?;
    let manifest = locator.get_manifest();
    if manifest.id != APP_ID {
        return Err(());
    }
    let installed = manifest.channel.trim();
    if !installed.is_empty()
        && installed != expected_channel
        && !installed.starts_with(&format!("{expected_channel}-"))
    {
        return Err(());
    }
    Ok(locator)
}

fn fetch_envelope(channel: &str) -> Result<String, ()> {
    let url = sidecar_url(channel);
    let agent = http_agent(ENVELOPE_TIMEOUT, 5);
    let mut response = agent.get(&url).call().map_err(|_| ())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_ENVELOPE_BYTES)
        .read_to_string()
        .map_err(|_| ())
}

fn download_package(
    expected: &VelopackAsset,
    local_file: &Path,
    progress_sender: Option<Sender<i16>>,
) -> Result<(), velopack::Error> {
    let url = package_url(&expected.Version, &expected.FileName);
    let agent = http_agent(DOWNLOAD_TIMEOUT, 5);
    let response = agent.get(&url).call().map_err(velopack::Error::from)?;
    let (head, body) = response.into_parts();
    if let Some(length) = head
        .headers
        .get("Content-Length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        && length != expected.Size
    {
        return Err(velopack::Error::SizeInvalid(
            local_file.to_path_buf(),
            expected.Size,
            length,
        ));
    }
    match fs::symlink_metadata(local_file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(velopack::Error::Other("package path is unsafe".into())),
        Ok(metadata) if metadata.is_dir() => {
            return Err(velopack::Error::Other("package path is unsafe".into()));
        }
        Ok(_) => {
            fs::remove_file(local_file)?;
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(local_file)?;
    let mut reader = body.into_reader();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let mut last = 0i16;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| velopack::Error::Other(error.to_string()))?;
        if read == 0 {
            break;
        }
        downloaded = downloaded
            .checked_add(read as u64)
            .ok_or_else(|| velopack::Error::Other("package is too large".into()))?;
        if downloaded > expected.Size {
            return Err(velopack::Error::SizeInvalid(
                local_file.to_path_buf(),
                expected.Size,
                downloaded,
            ));
        }
        file.write_all(&buffer[..read])?;
        if let Some(sender) = &progress_sender {
            let percent = ((downloaded as f64 / expected.Size as f64) * 100.0) as i16;
            if percent > last {
                last = percent;
                let _ = sender.send(percent.min(100));
            }
        }
    }
    file.flush()?;
    if downloaded != expected.Size {
        return Err(velopack::Error::SizeInvalid(
            local_file.to_path_buf(),
            expected.Size,
            downloaded,
        ));
    }
    if let Some(sender) = &progress_sender {
        let _ = sender.send(100);
    }
    Ok(())
}

fn package_url(version: &str, file_name: &str) -> String {
    format!("{REPO_BASE}/releases/download/v{version}/{file_name}")
}

fn sidecar_url(channel: &str) -> String {
    format!("{REPO_BASE}/releases/latest/download/update.{channel}.json")
}

fn http_agent(timeout: Duration, max_redirects: u32) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .max_redirects(max_redirects)
        .build()
        .into()
}

fn verify_envelope(
    envelope_json: &str,
    public_key: &VerifyingKey,
    expected_channel: &str,
) -> Result<VerifiedPolicy, ()> {
    let envelope: Envelope = serde_json::from_str(envelope_json).map_err(|_| ())?;
    if envelope.schema != 1 {
        return Err(());
    }
    let payload = decode_canonical(&envelope.payload)?;
    let signature_bytes = decode_canonical(&envelope.signature)?;
    let signature_array: [u8; 64] = signature_bytes.try_into().map_err(|_| ())?;
    public_key
        .verify_strict(&payload, &Signature::from_bytes(&signature_array))
        .map_err(|_| ())?;
    let policy: PolicyPayload = serde_json::from_slice(&payload).map_err(|_| ())?;
    if policy.schema != 1
        || policy.app != APP_ID
        || policy.channel != expected_channel
        || policy.mandatory
        || policy.assets.len() != 1
    {
        return Err(());
    }
    let asset = policy.assets.into_iter().next().ok_or(())?;
    validate_asset(&asset, expected_channel)?;
    let version = Version::parse(&asset.version).map_err(|_| ())?;
    Ok(VerifiedPolicy { asset, version })
}

fn decode_canonical(encoded: &str) -> Result<Vec<u8>, ()> {
    let bytes = STANDARD.decode(encoded).map_err(|_| ())?;
    if STANDARD.encode(&bytes) != encoded {
        return Err(());
    }
    Ok(bytes)
}

fn validate_asset(asset: &FeedAsset, channel: &str) -> Result<(), ()> {
    if asset.package_id != APP_ID {
        return Err(());
    }
    if !asset.kind.eq_ignore_ascii_case("Full") {
        return Err(());
    }
    let version = Version::parse(&asset.version).map_err(|_| ())?;
    if version.to_string() != asset.version || !version.pre.is_empty() || !version.build.is_empty()
    {
        return Err(());
    }
    let expected = expected_file_name(channel, &asset.version);
    if asset.file_name != expected || !safe_file_name(&asset.file_name) {
        return Err(());
    }
    if !is_hex(&asset.sha1, 40)
        || !is_hex(&asset.sha256, 64)
        || asset.size == 0
        || asset.size > MAX_PACKAGE_BYTES
    {
        return Err(());
    }
    Ok(())
}

fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
        && name.ends_with("-full.nupkg")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

fn expected_file_name(channel: &str, version: &str) -> String {
    if channel == "win" {
        format!("{APP_ID}-{version}-full.nupkg")
    } else {
        format!("{APP_ID}-{version}-{channel}-full.nupkg")
    }
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn to_velopack_asset(asset: &FeedAsset) -> VelopackAsset {
    VelopackAsset {
        PackageId: asset.package_id.clone(),
        Version: asset.version.clone(),
        Type: asset.kind.clone(),
        FileName: asset.file_name.clone(),
        SHA1: asset.sha1.clone(),
        SHA256: asset.sha256.clone(),
        Size: asset.size,
        NotesMarkdown: asset.notes_markdown.clone(),
        NotesHtml: asset.notes_html.clone(),
    }
}

fn feed_asset_from_velopack(asset: &VelopackAsset) -> Result<FeedAsset, ()> {
    let feed = FeedAsset {
        package_id: asset.PackageId.clone(),
        version: asset.Version.clone(),
        kind: asset.Type.clone(),
        file_name: asset.FileName.clone(),
        sha1: asset.SHA1.clone(),
        sha256: asset.SHA256.clone(),
        size: asset.Size,
        notes_markdown: asset.NotesMarkdown.clone(),
        notes_html: asset.NotesHtml.clone(),
    };
    let channel = target_channel().ok_or(())?;
    validate_asset(&feed, channel)?;
    Ok(feed)
}

fn same_identity(a: &VelopackAsset, b: &VelopackAsset) -> bool {
    a.PackageId == b.PackageId
        && a.Version == b.Version
        && a.Type.eq_ignore_ascii_case(&b.Type)
        && a.FileName == b.FileName
        && a.SHA256.eq_ignore_ascii_case(&b.SHA256)
        && a.Size == b.Size
}

fn package_path(packages_dir: &Path, file_name: &str) -> Result<PathBuf, Fail> {
    if !safe_file_name(file_name)
        || Path::new(file_name)
            .file_name()
            .is_none_or(|name| name != file_name)
    {
        return Err(Fail::Other);
    }
    Ok(packages_dir.join(file_name))
}

fn remove_regular_or_link(path: &Path) -> Result<(), ()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Err(()),
        Ok(_) => fs::remove_file(path).map_err(|_| ()),
        Err(_) => Err(()),
    }
}

fn verify_cached_file(path: &Path, asset: &VelopackAsset) -> Result<bool, ()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(());
    }
    if metadata.len() != asset.Size {
        return Ok(false);
    }
    let mut file = File::open(path).map_err(|_| ())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| ())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex.eq_ignore_ascii_case(&asset.SHA256))
}

impl Workspace {
    pub fn start_update_check(&mut self) {
        if self.update_state != State::Idle {
            return;
        }
        let Some(client) = self.update_client.clone() else {
            self.update_state = State::Disabled;
            return;
        };
        let Some(wake) = self.wake.clone() else {
            return;
        };
        self.update_state = State::Checking;
        let (sender, receiver) = mpsc::channel();
        self.update_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = client.check();
            let _ = sender.send(Reply::Checked(Box::new(result)));
            wake();
        });
    }

    pub fn download_update(&mut self) {
        if !self.update_action_allowed()
            || !matches!(self.update_state, State::Available | State::DownloadFailed)
        {
            return;
        }
        let (Some(client), Some(release), Some(wake)) = (
            self.update_client.clone(),
            self.update_release.clone(),
            self.wake.clone(),
        ) else {
            return;
        };
        self.update_state = State::Downloading { progress: 0 };
        let (sender, receiver) = mpsc::channel();
        self.update_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = client.download(&release, sender.clone(), wake.clone());
            let _ = sender.send(Reply::Downloaded(result));
            wake();
        });
    }

    pub fn dismiss_update(&mut self) {
        if self.update_receiver.is_some() {
            return;
        }
        if matches!(
            self.update_state,
            State::Available | State::DownloadFailed | State::Ready { .. }
        ) {
            self.update_state = State::Dismissed;
        }
    }

    pub fn prepare_install_update(&mut self) {
        if !self.update_action_allowed() {
            return;
        }
        if matches!(self.update_state, State::Ready { confirm: false, .. }) {
            self.update_state = State::Ready {
                confirm: true,
                failed: false,
            };
        }
    }

    pub fn cancel_install_update(&mut self) {
        if matches!(self.update_state, State::Ready { confirm: true, .. }) {
            self.update_state = State::Ready {
                confirm: false,
                failed: false,
            };
        }
    }

    pub fn confirm_install_update(&mut self) {
        if !self.update_action_allowed() {
            return;
        }
        if !matches!(self.update_state, State::Ready { confirm: true, .. }) {
            return;
        }
        let (Some(client), Some(release), Some(wake)) = (
            self.update_client.clone(),
            self.update_release.clone(),
            self.wake.clone(),
        ) else {
            return;
        };
        self.update_state = State::Applying;
        let (sender, receiver) = mpsc::channel();
        self.update_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = client.apply(&release);
            let _ = sender.send(Reply::Applied(result));
            wake();
        });
    }

    fn update_action_allowed(&self) -> bool {
        self.update_receiver.is_none()
            && self.setup.screen == Screen::Tasks
            && self.setup.job.is_none()
    }

    pub fn poll_update(&mut self) -> (bool, bool) {
        let Some(receiver) = self.update_receiver.take() else {
            return (false, false);
        };
        let mut changed = false;
        loop {
            match receiver.try_recv() {
                Ok(Reply::Checked(boxed)) => match *boxed {
                    Ok(Some(release)) => {
                        self.update_release = Some(release);
                        self.update_state = State::Available;
                        return (true, false);
                    }
                    _ => {
                        self.update_state = State::Disabled;
                        return (true, false);
                    }
                },
                Ok(Reply::Progress(progress)) => {
                    if let State::Downloading { progress: current } = &mut self.update_state
                        && *current != progress
                    {
                        *current = progress;
                        changed = true;
                    }
                }
                Ok(Reply::Downloaded(Ok(()))) => {
                    self.update_state = State::Ready {
                        confirm: false,
                        failed: false,
                    };
                    return (true, false);
                }
                Ok(Reply::Downloaded(Err(_))) => {
                    self.update_state = State::DownloadFailed;
                    return (true, false);
                }
                Ok(Reply::Applied(Ok(()))) => {
                    self.update_state = State::Applying;
                    return (true, true);
                }
                Ok(Reply::Applied(Err(Fail::Cache))) => {
                    self.update_state = State::Available;
                    return (true, false);
                }
                Ok(Reply::Applied(Err(Fail::Other))) => {
                    self.update_state = State::Ready {
                        confirm: false,
                        failed: true,
                    };
                    return (true, false);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.update_receiver = Some(receiver);
                    return (changed, false);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    match self.update_state {
                        State::Checking => {
                            self.update_state = State::Disabled;
                            changed = true;
                        }
                        State::Downloading { .. } => {
                            self.update_state = State::DownloadFailed;
                            changed = true;
                        }
                        State::Applying => {
                            self.update_state = State::Ready {
                                confirm: false,
                                failed: true,
                            };
                            changed = true;
                        }
                        _ => {}
                    }
                    return (changed, false);
                }
            }
        }
    }
}
