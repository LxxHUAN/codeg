//! Read-only liveness probe for the broker used by workbuddyBroker.mjs.
//! The handshake and GetPipe stop before any model or account request.
use std::collections::BTreeMap;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_DISCOVERY_BYTES: u64 = 4096;
const MAX_FRAME_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct Discovery {
    endpoint: String,
    ticket: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProbeError {
    #[error("WorkBuddy desktop IPC is unavailable")]
    Unavailable,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}: {1}")]
    Io(&'static str, #[source] io::Error),
    #[error("Could not inspect the WorkBuddy endpoint: {0}")]
    Inspection(#[from] tokio::task::JoinError),
}

fn discovery_io(error: io::Error) -> ProbeError {
    match error.kind() {
        io::ErrorKind::NotFound => ProbeError::Unavailable,
        _ => ProbeError::Io("Could not read the WorkBuddy endpoint", error),
    }
}

fn connect_io(error: io::Error) -> ProbeError {
    #[cfg(windows)]
    if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED as i32)
    {
        return ProbeError::Unavailable;
    }
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut => {
            ProbeError::Unavailable
        }
        _ => ProbeError::Io("Could not connect to the WorkBuddy endpoint", error),
    }
}

pub(super) async fn probe(
    config_dir: PathBuf,
    runtime_env: &BTreeMap<String, String>,
) -> Result<(), ProbeError> {
    #[cfg(unix)]
    let runtime_env = runtime_env.clone();
    #[cfg(not(unix))]
    let _ = runtime_env;

    tokio::time::timeout(TIMEOUT, async move {
        let discovery = tokio::task::spawn_blocking(move || {
            let discovery = discover(&config_dir)?;
            #[cfg(unix)]
            validate_unix_endpoint(&discovery.endpoint, &config_dir, &runtime_env)?;
            #[cfg(windows)]
            if !discovery
                .endpoint
                .strip_prefix(r"\\.\pipe\wbipc-")
                .is_some_and(is_hex)
            {
                return Err(ProbeError::Invalid("Untrusted WorkBuddy named pipe path"));
            }
            Ok::<_, ProbeError>(discovery)
        })
        .await??;

        #[cfg(windows)]
        let socket = connect_pipe(&discovery.endpoint).await?;
        #[cfg(unix)]
        let socket = tokio::net::UnixStream::connect(&discovery.endpoint)
            .await
            .map_err(connect_io)?;
        handshake(socket, &discovery).await
    })
    .await
    .map_err(|_| ProbeError::Unavailable)?
}

#[cfg(windows)]
async fn connect_pipe(
    endpoint: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, ProbeError> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    loop {
        match ClientOptions::new().open(endpoint) {
            Ok(client) => return Ok(client),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            Err(error) => return Err(connect_io(error)),
        }
    }
}

fn discover(config_dir: &Path) -> Result<Discovery, ProbeError> {
    let untrusted = || ProbeError::Invalid("Untrusted WorkBuddy endpoint file or directory");
    if !config_dir.is_absolute() {
        return Err(untrusted());
    }
    let config_metadata = fs::symlink_metadata(config_dir).map_err(discovery_io)?;
    if !config_metadata.is_dir() || !owned(&config_metadata, None) {
        return Err(untrusted());
    }
    let ipc_dir = config_dir.join("wbipc");
    let metadata = fs::symlink_metadata(&ipc_dir).map_err(discovery_io)?;
    if !metadata.is_dir() || !owned(&metadata, Some(0o700)) {
        return Err(untrusted());
    }
    let path = ipc_dir.join("endpoint.json");
    let before = fs::symlink_metadata(&path).map_err(discovery_io)?;
    if !before.is_file() || !owned(&before, Some(0o600)) || before.len() > MAX_DISCOVERY_BYTES {
        return Err(untrusted());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(discovery_io)?;
    let after = file.metadata().map_err(discovery_io)?;
    if !after.is_file() || !owned(&after, Some(0o600)) || before.len() != after.len() {
        return Err(untrusted());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.ino() != after.ino() || before.dev() != after.dev() {
            return Err(untrusted());
        }
    }
    let mut raw = Vec::new();
    file.take(MAX_DISCOVERY_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(discovery_io)?;
    if raw.len() as u64 != after.len() {
        raw.fill(0);
        return Err(untrusted());
    }
    let discovery = serde_json::from_slice::<Discovery>(&raw);
    raw.fill(0);
    match discovery {
        Ok(discovery) if base64url_token(&discovery.ticket, 43) => Ok(discovery),
        Err(error) if error.is_eof() => Err(ProbeError::Unavailable),
        _ => Err(ProbeError::Invalid("Invalid WorkBuddy endpoint metadata")),
    }
}

#[cfg(windows)]
fn owned(metadata: &Metadata, _mode: Option<u32>) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

#[cfg(unix)]
fn owned(metadata: &Metadata, mode: Option<u32>) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid has no arguments or memory access.
    let uid = unsafe { libc::getuid() };
    metadata.uid() == uid && mode.is_none_or(|mode| metadata.mode() & 0o777 == mode)
}

#[cfg(unix)]
fn validate_unix_endpoint(
    endpoint: &str,
    config_dir: &Path,
    runtime_env: &BTreeMap<String, String>,
) -> Result<(), ProbeError> {
    use std::os::unix::fs::FileTypeExt;

    let untrusted = || ProbeError::Invalid("Untrusted WorkBuddy socket path or permissions");
    let endpoint = Path::new(endpoint);
    if !endpoint.is_absolute()
        || !endpoint
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("b-"))
            .and_then(|name| name.strip_suffix(".sock"))
            .is_some_and(is_hex)
    {
        return Err(untrusted());
    }
    let runtime_dir = unix_runtime_dir(config_dir, runtime_env).ok_or_else(untrusted)?;
    let ipc_dir = runtime_dir.join("wbipc");
    for dir in [&runtime_dir, &ipc_dir] {
        let metadata = fs::symlink_metadata(dir).map_err(discovery_io)?;
        if !metadata.is_dir() || !owned(&metadata, Some(0o700)) {
            return Err(untrusted());
        }
    }
    let endpoint_parent = fs::canonicalize(endpoint.parent().ok_or_else(untrusted)?)
        .map_err(|error| ProbeError::Io("Could not resolve the WorkBuddy socket parent", error))?;
    if endpoint_parent != fs::canonicalize(ipc_dir).map_err(discovery_io)? {
        return Err(untrusted());
    }
    let metadata = fs::symlink_metadata(endpoint).map_err(discovery_io)?;
    if !metadata.file_type().is_socket() || !owned(&metadata, Some(0o600)) {
        return Err(untrusted());
    }
    Ok(())
}

#[cfg(unix)]
fn unix_runtime_dir(config_dir: &Path, runtime_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    use super::launch_env_value;
    use sha1::Sha1;

    // SAFETY: getuid has no arguments or memory access.
    let uid = unsafe { libc::getuid() };
    let key = format!("{:x}", Sha1::digest(config_dir.to_str()?.as_bytes()));
    if cfg!(target_os = "linux") {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let writable = |dir: &Path| {
            dir.is_dir()
                && CString::new(dir.as_os_str().as_bytes()).is_ok_and(|dir| {
                    // SAFETY: CString supplies a valid NUL-terminated path.
                    unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
                })
        };
        let runtime = launch_env_value(runtime_env, "XDG_RUNTIME_DIR")
            .map(|dir| PathBuf::from(dir.trim()))
            .filter(|dir| writable(dir));
        let user_run = PathBuf::from(format!("/run/user/{uid}"));
        if let Some(root) = runtime.or_else(|| writable(&user_run).then_some(user_run)) {
            return Some(root.join("workbuddy").join(&key[..12]));
        }
    }
    let uid_hash = format!("{:x}", Sha1::digest(uid.to_string().as_bytes()));
    let temp = ["TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(|key| launch_env_value(runtime_env, key))
        .find(|dir| !dir.is_empty())
        .unwrap_or_else(|| "/tmp".into());
    Some(
        Path::new(temp.trim())
            .join(format!("wb-{}", &uid_hash[..6]))
            .join(&key[..12]),
    )
}

fn is_hex(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn base64url_token(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn proof_mac(
    discovery: &Discovery,
    side: &str,
    client_nonce: &str,
    server_nonce: &str,
) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(discovery.ticket.as_bytes())
        .expect("HMAC accepts any key length");
    for field in [side, "1", &discovery.endpoint, client_nonce, server_nonce] {
        mac.update(&(field.len() as u32).to_be_bytes());
        mac.update(field.as_bytes());
    }
    mac
}

async fn handshake(
    socket: impl AsyncRead + AsyncWrite + Unpin,
    discovery: &Discovery,
) -> Result<(), ProbeError> {
    let mut socket = BufReader::new(socket);
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let client_nonce = URL_SAFE_NO_PAD.encode(nonce);
    let ticket_id = format!("{:x}", Sha256::digest(discovery.ticket.as_bytes()));
    write_frame(
        &mut socket,
        json!({
            "type": "session_hello",
            "protocol_min": 1,
            "protocol_max": 1,
            "client_nonce": client_nonce,
            "ticket_id": &ticket_id[..16],
            "client": { "kind": "codeg", "id": "codeg.workbuddy", "version": "1" },
        }),
    )
    .await?;

    let challenge = read_frame(&mut socket).await?;
    let invalid_challenge = || ProbeError::Invalid("Invalid WorkBuddy handshake challenge");
    let server_nonce = challenge["server_nonce"]
        .as_str()
        .ok_or_else(invalid_challenge)?;
    if challenge["type"] != "session_challenge"
        || challenge["protocol"] != 1
        || !base64url_token(server_nonce, 22)
    {
        return Err(invalid_challenge());
    }
    let invalid_proof = || ProbeError::Invalid("WorkBuddy broker HMAC verification failed");
    let server_proof = URL_SAFE_NO_PAD
        .decode(
            challenge["server_proof"]
                .as_str()
                .ok_or_else(invalid_proof)?,
        )
        .map_err(|_| invalid_proof())?;
    proof_mac(discovery, "wbipc-s", &client_nonce, server_nonce)
        .verify_slice(&server_proof)
        .map_err(|_| invalid_proof())?;
    let client_proof = proof_mac(discovery, "wbipc-c", &client_nonce, server_nonce)
        .finalize()
        .into_bytes();
    write_frame(
        &mut socket,
        json!({
            "type": "session_prove",
            "client_proof": URL_SAFE_NO_PAD.encode(client_proof),
        }),
    )
    .await?;

    let ack = read_frame(&mut socket).await?;
    let invalid_ack = || ProbeError::Invalid("Invalid WorkBuddy handshake acknowledgement");
    let pipes = ack["pipes"].as_array().ok_or_else(invalid_ack)?;
    if ack["type"] != "session_hello_ack"
        || ack["protocol"] != 1
        || !ack["max_inflight"]
            .as_u64()
            .is_some_and(|limit| (1..=9_007_199_254_740_991).contains(&limit))
        || !pipes.iter().all(Value::is_string)
        || !pipes.iter().any(|pipe| pipe == "wb.request")
    {
        return Err(invalid_ack());
    }
    write_frame(
        &mut socket,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "broker/GetPipe",
            "params": { "pipe": "wb.request" },
        }),
    )
    .await?;
    let pipe = read_frame(&mut socket).await?;
    (pipe["jsonrpc"] == "2.0"
        && pipe["id"] == 1
        && pipe.get("error").is_none()
        && pipe["result"]["channel"] == "c:wb.request"
        && pipe["result"]["methods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|method| method == "http.fetch")))
    .then_some(())
    .ok_or(ProbeError::Invalid(
        "Invalid WorkBuddy broker request-pipe response",
    ))
}

async fn write_frame(
    socket: &mut (impl AsyncWrite + Unpin),
    frame: Value,
) -> Result<(), ProbeError> {
    let mut bytes = frame.to_string().into_bytes();
    bytes.push(b'\n');
    socket
        .write_all(&bytes)
        .await
        .map_err(|error| ProbeError::Io("Could not write the WorkBuddy handshake", error))
}

async fn read_frame(socket: &mut BufReader<impl AsyncRead + Unpin>) -> Result<Value, ProbeError> {
    let mut line = Vec::new();
    socket
        .take(MAX_FRAME_BYTES + 1)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|error| ProbeError::Io("Could not read the WorkBuddy handshake", error))?;
    if line.last() != Some(&b'\n') {
        return Err(ProbeError::Invalid(
            "Incomplete or oversized WorkBuddy handshake frame",
        ));
    }
    serde_json::from_slice(&line)
        .map_err(|_| ProbeError::Invalid("Malformed WorkBuddy handshake frame"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const SERVER_NONCE: &str = "BBBBBBBBBBBBBBBBBBBBBA";

    #[test]
    fn workbuddy_handshake_matches_the_node_hmac_vectors() {
        let discovery = Discovery {
            endpoint: r"\\.\pipe\wbipc-abcd".into(),
            ticket: TICKET.into(),
        };
        let client_nonce = "CCCCCCCCCCCCCCCCCCCCCA";
        for (side, expected) in [
            ("wbipc-s", "qIXTa8hHaa3fHDEw4JwVQ5PjaB0K1_b57iPMvk_l8J0"),
            ("wbipc-c", "zR63DTGv6RVeWP8MCHOS6pYEHyh_6pP1KH--b5cu7m8"),
        ] {
            let proof = proof_mac(&discovery, side, client_nonce, SERVER_NONCE).finalize();
            assert_eq!(URL_SAFE_NO_PAD.encode(proof.into_bytes()), expected);
        }
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        env: BTreeMap<String, String>,
        discovery: Discovery,
    }

    impl Fixture {
        fn new() -> Self {
            #[cfg(windows)]
            let temp = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            let temp = tempfile::tempdir_in("/tmp").unwrap();
            let home = temp.path().join("custom-home");
            let ipc_dir = home.join("wbipc");
            fs::create_dir_all(&ipc_dir).unwrap();
            let mut env =
                BTreeMap::from([("WORKBUDDY_HOME".into(), home.to_str().unwrap().into())]);
            #[cfg(windows)]
            let endpoint = format!(r"\\.\pipe\wbipc-{}", uuid::Uuid::new_v4().simple());
            #[cfg(unix)]
            let endpoint = {
                use std::os::unix::fs::PermissionsExt;
                env.insert(
                    "XDG_RUNTIME_DIR".into(),
                    temp.path().to_str().unwrap().into(),
                );
                env.insert("TMPDIR".into(), temp.path().to_str().unwrap().into());
                let runtime_dir = unix_runtime_dir(&home, &env).unwrap();
                let socket_dir = runtime_dir.join("wbipc");
                fs::create_dir_all(&socket_dir).unwrap();
                for dir in [&ipc_dir, &runtime_dir, &socket_dir] {
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
                }
                socket_dir.join("b-abcd.sock").to_str().unwrap().to_owned()
            };
            #[cfg(windows)]
            env.insert("USERPROFILE".into(), temp.path().to_str().unwrap().into());
            let file = ipc_dir.join("endpoint.json");
            fs::write(
                &file,
                json!({ "endpoint": &endpoint, "ticket": TICKET }).to_string(),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
            }
            Self {
                _temp: temp,
                env,
                discovery: Discovery {
                    endpoint,
                    ticket: TICKET.into(),
                },
            }
        }

        #[cfg(windows)]
        fn listen(&self) -> tokio::net::windows::named_pipe::NamedPipeServer {
            tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&self.discovery.endpoint)
                .unwrap()
        }

        #[cfg(unix)]
        fn listen(&self) -> tokio::net::UnixListener {
            use std::os::unix::fs::PermissionsExt;
            let listener = tokio::net::UnixListener::bind(&self.discovery.endpoint).unwrap();
            fs::set_permissions(&self.discovery.endpoint, fs::Permissions::from_mode(0o600))
                .unwrap();
            listener
        }
    }

    #[tokio::test]
    async fn workbuddy_probe_rejects_a_stale_endpoint_file() {
        let fixture = Fixture::new();
        drop(fixture.listen());
        assert!(matches!(
            super::super::probe_desktop(&fixture.env).await,
            Err(ProbeError::Unavailable)
        ));
    }

    #[tokio::test]
    async fn workbuddy_probe_retains_an_untrusted_endpoint_error() {
        let fixture = Fixture::new();
        let path = Path::new(&fixture.env["WORKBUDDY_HOME"]).join("wbipc/endpoint.json");
        fs::write(
            path,
            json!({"endpoint": "untrusted", "ticket": TICKET}).to_string(),
        )
        .unwrap();
        assert!(matches!(
            super::super::probe_desktop(&fixture.env).await,
            Err(ProbeError::Invalid(reason)) if reason.contains("Untrusted")
        ));
        for classify in [discovery_io, connect_io] {
            assert!(matches!(
                classify(io::Error::from(io::ErrorKind::PermissionDenied)),
                ProbeError::Io(_, error) if error.kind() == io::ErrorKind::PermissionDenied
            ));
        }
    }

    #[tokio::test]
    async fn workbuddy_handshake_keeps_protocol_and_hmac_errors() {
        let discovery = Discovery {
            endpoint: "fixture".into(),
            ticket: TICKET.into(),
        };
        for (frame, expected) in [
            (
                json!({"type": "unexpected"}),
                "Invalid WorkBuddy handshake challenge",
            ),
            (
                json!({
                    "type": "session_challenge", "protocol": 1, "server_nonce": SERVER_NONCE,
                    "server_proof": TICKET,
                }),
                "WorkBuddy broker HMAC verification failed",
            ),
        ] {
            let (client, server) = tokio::io::duplex(1024);
            let respond = async {
                let mut socket = BufReader::new(server);
                read_frame(&mut socket).await.unwrap();
                write_frame(&mut socket, frame).await.unwrap();
            };
            let (result, ()) = tokio::join!(handshake(client, &discovery), respond);
            assert!(matches!(result, Err(ProbeError::Invalid(reason)) if reason == expected));
        }
    }

    #[tokio::test]
    async fn workbuddy_probe_completes_handshake_and_peeks_at_no_account_data() {
        let fixture = Fixture::new();
        let listener = fixture.listen();
        let server = async {
            #[cfg(windows)]
            let mut socket = {
                listener.connect().await.unwrap();
                BufReader::new(listener)
            };
            #[cfg(unix)]
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            let hello = read_frame(&mut socket).await.unwrap();
            assert_eq!(hello["type"], "session_hello");
            assert_eq!(hello["client"]["id"], "codeg.workbuddy");
            let nonce = hello["client_nonce"].as_str().unwrap();
            let proof = |side| {
                URL_SAFE_NO_PAD.encode(
                    proof_mac(&fixture.discovery, side, nonce, SERVER_NONCE)
                        .finalize()
                        .into_bytes(),
                )
            };
            write_frame(
                &mut socket,
                json!({
                    "type": "session_challenge", "protocol": 1, "server_nonce": SERVER_NONCE,
                    "server_proof": proof("wbipc-s")
                }),
            )
            .await
            .unwrap();
            let prove = read_frame(&mut socket).await.unwrap();
            assert_eq!(prove["type"], "session_prove");
            assert_eq!(prove["client_proof"], proof("wbipc-c"));
            write_frame(&mut socket, json!({
                "type": "session_hello_ack", "protocol": 1, "max_inflight": 8, "pipes": ["wb.request"]
            })).await.unwrap();
            let get_pipe = read_frame(&mut socket).await.unwrap();
            assert_eq!(get_pipe["method"], "broker/GetPipe");
            assert_eq!(get_pipe["params"]["pipe"], "wb.request");
            write_frame(&mut socket, json!({
                "jsonrpc": "2.0", "id": 1, "result": { "channel": "c:wb.request", "methods": ["http.fetch"] }
            })).await.unwrap();
            assert!(read_frame(&mut socket).await.is_err());
        };
        let (ready, completed) = tokio::join!(
            super::super::probe_desktop(&fixture.env),
            tokio::time::timeout(Duration::from_secs(3), server),
        );
        ready.unwrap();
        completed.expect("the fake broker handshake must finish");
    }

    #[tokio::test]
    async fn workbuddy_probe_times_out_on_a_listening_pipe_with_no_handshake() {
        let fixture = Fixture::new();
        let _listener = fixture.listen();
        let ready = tokio::time::timeout(
            Duration::from_secs(2),
            super::super::probe_desktop(&fixture.env),
        )
        .await
        .expect("preflight must bound a silent broker");
        assert!(matches!(ready, Err(ProbeError::Unavailable)));
    }
}
