use std::env;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Config, Handle, Handler, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, load_secret_key};
use russh::{ChannelMsg, Disconnect, Preferred};
use zeroize::Zeroizing;

use crate::deploy::config::{HostKeyPolicy, LinshipConfig, ResolvedHop};
use crate::deploy::known_hosts::{default_known_hosts_path, user_home_dir, verify_host_key};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConnectOptions {
    pub known_hosts_path: Option<PathBuf>,
    pub connect_timeout: Duration,
    pub inactivity_timeout: Duration,
    pub keepalive_interval: Option<Duration>,
    pub keepalive_max: usize,
    pub interactive_password: bool,
    pub use_ssh_agent: bool,
}

impl Default for SshConnectOptions {
    fn default() -> Self {
        Self {
            known_hosts_path: None,
            connect_timeout: Duration::from_secs(20),
            inactivity_timeout: Duration::from_secs(60),
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            interactive_password: true,
            use_ssh_agent: true,
        }
    }
}

pub struct SshHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    known_hosts_path: PathBuf,
    last_host_key_error: Arc<Mutex<Option<String>>>,
}

impl SshHandler {
    fn new(
        host: String,
        port: u16,
        policy: HostKeyPolicy,
        known_hosts_path: PathBuf,
        last_host_key_error: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            host,
            port,
            policy,
            known_hosts_path,
            last_host_key_error,
        }
    }
}

impl Handler for SshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        match verify_host_key(
            &self.host,
            self.port,
            server_public_key,
            self.policy,
            &self.known_hosts_path,
        ) {
            Ok(()) => Ok(true),
            Err(message) => {
                if let Ok(mut slot) = self.last_host_key_error.lock() {
                    *slot = Some(message);
                }
                Ok(false)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteExecOutput {
    pub exit_status: u32,
    pub stdout: String,
    pub stderr: String,
}

pub struct SshConnection {
    session: Handle<SshHandler>,
    jump_sessions: Vec<Handle<SshHandler>>,
}

impl SshConnection {
    pub fn session(&self) -> &Handle<SshHandler> {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut Handle<SshHandler> {
        &mut self.session
    }

    pub async fn exec(&self, command: &str) -> Result<RemoteExecOutput, String> {
        self.exec_internal(command, false).await
    }

    pub async fn exec_checked(
        &self,
        command: &str,
        stream_output: bool,
    ) -> Result<RemoteExecOutput, String> {
        let output = self.exec_internal(command, stream_output).await?;
        if output.exit_status == 0 {
            Ok(output)
        } else {
            let detail = if !output.stderr.trim().is_empty() {
                format!(": {}", output.stderr.trim())
            } else if !output.stdout.trim().is_empty() {
                format!(": {}", output.stdout.trim())
            } else {
                String::new()
            };
            Err(format!(
                "remote command `{command}` exited with status {}{detail}",
                output.exit_status
            ))
        }
    }

    async fn exec_internal(
        &self,
        command: &str,
        stream_output: bool,
    ) -> Result<RemoteExecOutput, String> {
        let mut channel = self
            .session
            .channel_open_session()
            .await
            .map_err(|error| format!("failed to open SSH session channel for exec: {error}"))?;
        channel
            .exec(true, command)
            .await
            .map_err(|error| format!("failed to execute remote command `{command}`: {error}"))?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_status: Option<u32> = None;

        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    if stream_output {
                        let mut out = std::io::stdout();
                        let _ = out.write_all(&data);
                        let _ = out.flush();
                    }
                    stdout.extend_from_slice(&data);
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    if stream_output {
                        let mut err = std::io::stderr();
                        let _ = err.write_all(&data);
                        let _ = err.flush();
                    }
                    stderr.extend_from_slice(&data);
                }
                ChannelMsg::ExitStatus {
                    exit_status: status,
                } => {
                    exit_status = Some(status);
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }

        Ok(RemoteExecOutput {
            exit_status: exit_status.unwrap_or(0),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
        })
    }

    pub async fn close(self) -> Result<(), String> {
        let _ = self
            .session
            .disconnect(Disconnect::ByApplication, "done", "en")
            .await;

        for jump in self.jump_sessions.into_iter().rev() {
            let _ = jump
                .disconnect(Disconnect::ByApplication, "done", "en")
                .await;
        }

        Ok(())
    }
}

pub async fn connect_host(
    config: &LinshipConfig,
    host_name: &str,
    options: &SshConnectOptions,
) -> Result<SshConnection, String> {
    let hops = config.resolve_hop_chain(host_name)?;
    connect_hops(&hops, &config.base_dir, options).await
}

pub async fn connect_hops(
    hops: &[ResolvedHop],
    base_dir: &Path,
    options: &SshConnectOptions,
) -> Result<SshConnection, String> {
    if hops.is_empty() {
        return Err("SSH hop chain cannot be empty".to_string());
    }

    let known_hosts_path = match &options.known_hosts_path {
        Some(path) => expand_tilde_path(path),
        None => default_known_hosts_path()?,
    };

    let client_cfg = Arc::new(Config {
        inactivity_timeout: Some(options.inactivity_timeout),
        keepalive_interval: options.keepalive_interval,
        keepalive_max: options.keepalive_max,
        preferred: Preferred::default(),
        ..Config::default()
    });

    let first_hop = &hops[0];
    let mut current_session = connect_first_hop(
        Arc::clone(&client_cfg),
        first_hop,
        &known_hosts_path,
        options,
    )
    .await?;
    authenticate_hop(&mut current_session, first_hop, base_dir, options).await?;

    let mut jump_sessions = Vec::with_capacity(hops.len().saturating_sub(1));

    for hop in &hops[1..] {
        let channel = tokio::time::timeout(
            options.connect_timeout,
            current_session.channel_open_direct_tcpip(
                hop.host.clone(),
                u32::from(hop.port),
                "127.0.0.1",
                0,
            ),
        )
        .await
        .map_err(|_| {
            format!(
                "timed out opening direct-tcpip tunnel to {} ({}:{})",
                hop.name, hop.host, hop.port
            )
        })?
        .map_err(|error| {
            format!(
                "failed to open direct-tcpip tunnel to {} ({}:{}): {error}",
                hop.name, hop.host, hop.port
            )
        })?;

        let next_session = connect_tunneled_hop(
            Arc::clone(&client_cfg),
            channel.into_stream(),
            hop,
            &known_hosts_path,
            options,
        )
        .await?;

        jump_sessions.push(current_session);
        current_session = next_session;
        authenticate_hop(&mut current_session, hop, base_dir, options).await?;
    }

    Ok(SshConnection {
        session: current_session,
        jump_sessions,
    })
}

async fn connect_first_hop(
    client_cfg: Arc<Config>,
    hop: &ResolvedHop,
    known_hosts_path: &Path,
    options: &SshConnectOptions,
) -> Result<Handle<SshHandler>, String> {
    let host_key_err = Arc::new(Mutex::new(None));
    let handler = SshHandler::new(
        hop.host.clone(),
        hop.port,
        hop.config.host_key_checking,
        known_hosts_path.to_path_buf(),
        Arc::clone(&host_key_err),
    );

    let connect_result = tokio::time::timeout(
        options.connect_timeout,
        client::connect(client_cfg, (hop.host.as_str(), hop.port), handler),
    )
    .await
    .map_err(|_| {
        format!(
            "timed out connecting to SSH host `{}` ({}:{})",
            hop.name, hop.host, hop.port
        )
    })?;

    connect_result.map_err(|error| format_connect_error(hop, error, &host_key_err))
}

async fn connect_tunneled_hop<R>(
    client_cfg: Arc<Config>,
    stream: R,
    hop: &ResolvedHop,
    known_hosts_path: &Path,
    options: &SshConnectOptions,
) -> Result<Handle<SshHandler>, String>
where
    R: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let host_key_err = Arc::new(Mutex::new(None));
    let handler = SshHandler::new(
        hop.host.clone(),
        hop.port,
        hop.config.host_key_checking,
        known_hosts_path.to_path_buf(),
        Arc::clone(&host_key_err),
    );

    let connect_result = tokio::time::timeout(
        options.connect_timeout,
        client::connect_stream(client_cfg, stream, handler),
    )
    .await
    .map_err(|_| {
        format!(
            "timed out performing SSH handshake with `{}` ({}:{}) over jump tunnel",
            hop.name, hop.host, hop.port
        )
    })?;

    connect_result.map_err(|error| format_connect_error(hop, error, &host_key_err))
}

fn format_connect_error(
    hop: &ResolvedHop,
    error: russh::Error,
    host_key_err: &Arc<Mutex<Option<String>>>,
) -> String {
    if let Ok(guard) = host_key_err.lock()
        && let Some(detail) = guard.as_ref()
    {
        return format!("host `{}`: {detail}", hop.name);
    }

    format!(
        "failed to connect to SSH host `{}` ({}:{}): {error}",
        hop.name, hop.host, hop.port
    )
}

async fn authenticate_hop(
    session: &mut Handle<SshHandler>,
    hop: &ResolvedHop,
    base_dir: &Path,
    options: &SshConnectOptions,
) -> Result<(), String> {
    let mut attempted = Vec::new();

    // 1. Explicit identity_file (with optional passphrase_env or interactive passphrase prompt)
    if let Some(identity) = &hop.config.identity_file {
        let key_path = resolve_key_path(identity, base_dir);
        let passphrase = hop
            .config
            .resolve_passphrase_with(|name| env::var(name).ok())?
            .map(Zeroizing::new);
        attempted.push(format!("identity_file({})", key_path.display()));
        if try_publickey_auth(
            session,
            &hop.user,
            &key_path,
            passphrase,
            options.interactive_password,
        )
        .await?
        {
            return Ok(());
        }
    }

    // 2. Configured password (password_env or inline password), with keyboard-interactive fallback
    if let Some(password) = hop
        .config
        .resolve_password_with(|name| env::var(name).ok())?
        .map(Zeroizing::new)
    {
        if hop.config.uses_inline_password() {
            eprintln!(
                "linship: warning: host `{}` uses inline plaintext `password` in linship.toml; prefer `identity_file`, `password_env`, or `prompt_password`",
                hop.name
            );
        }
        attempted.push("password".to_string());
        if try_password_or_kbd_interactive(session, hop, &password, &mut attempted).await? {
            return Ok(());
        }
    }

    // 3. Explicit interactive password prompt (non-blocking on Tokio worker threads)
    if hop.config.prompt_password {
        if !options.interactive_password {
            return Err(format!(
                "host `{}` requires interactive password prompt, but interactive prompts are disabled",
                hop.name
            ));
        }
        let prompt = format!("SSH password for {} ({}): ", hop.name, hop.endpoint());
        let password = prompt_secret_nonblocking(prompt)
            .await
            .map_err(|error| format!("failed to read SSH password for `{}`: {error}", hop.name))?;
        attempted.push("prompt-password".to_string());
        if try_password_or_kbd_interactive(session, hop, &password, &mut attempted).await? {
            return Ok(());
        }
    }

    // 4. SSH agent keys (when no explicit identity_file was provided)
    if hop.config.identity_file.is_none()
        && options.use_ssh_agent
        && try_ssh_agent_auth(session, &hop.user, &mut attempted).await
    {
        return Ok(());
    }

    // 5. Default ~/.ssh keys when no explicit identity_file was provided
    if hop.config.identity_file.is_none() {
        for default_key in default_ssh_key_paths() {
            if !default_key.is_file() {
                continue;
            }
            attempted.push(format!("default-key({})", default_key.display()));
            if let Ok(true) =
                try_publickey_auth(session, &hop.user, &default_key, None, false).await
            {
                return Ok(());
            }
        }
    }

    Err(format!(
        "SSH authentication failed for `{}` ({}) after trying: {}",
        hop.name,
        hop.endpoint(),
        if attempted.is_empty() {
            "no credentials configured or default SSH keys found".to_string()
        } else {
            attempted.join(", ")
        }
    ))
}

async fn try_password_or_kbd_interactive(
    session: &mut Handle<SshHandler>,
    hop: &ResolvedHop,
    password: &Zeroizing<String>,
    attempted: &mut Vec<String>,
) -> Result<bool, String> {
    let result = session
        .authenticate_password(hop.user.clone(), password.as_str())
        .await
        .map_err(|error| {
            format!(
                "password authentication error for `{}` ({}): {error}",
                hop.name,
                hop.endpoint()
            )
        })?;
    if auth_succeeded(&result) {
        return Ok(true);
    }

    attempted.push("keyboard-interactive".to_string());
    try_keyboard_interactive_with_password(session, hop, password).await
}

async fn try_keyboard_interactive_with_password(
    session: &mut Handle<SshHandler>,
    hop: &ResolvedHop,
    password: &Zeroizing<String>,
) -> Result<bool, String> {
    const MAX_ROUNDS: usize = 5;

    let mut reply = match session
        .authenticate_keyboard_interactive_start(hop.user.clone(), None)
        .await
    {
        Ok(reply) => reply,
        Err(error) => {
            return Err(format!(
                "keyboard-interactive authentication error for `{}` ({}): {error}",
                hop.name,
                hop.endpoint()
            ));
        }
    };

    for _ in 0..MAX_ROUNDS {
        match reply {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let responses: Vec<String> = prompts
                    .iter()
                    .map(|_| password.as_str().to_string())
                    .collect();
                reply = session
                    .authenticate_keyboard_interactive_respond(responses)
                    .await
                    .map_err(|error| {
                        format!(
                            "keyboard-interactive response error for `{}` ({}): {error}",
                            hop.name,
                            hop.endpoint()
                        )
                    })?;
            }
        }
    }

    Ok(false)
}

async fn try_ssh_agent_auth(
    session: &mut Handle<SshHandler>,
    user: &str,
    attempted: &mut Vec<String>,
) -> bool {
    #[cfg(unix)]
    {
        let Ok(mut agent) = AgentClient::connect_env().await else {
            return false;
        };
        authenticate_with_agent(session, user, &mut agent, attempted).await
    }

    #[cfg(windows)]
    {
        let Ok(mut agent) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await
        else {
            return false;
        };
        authenticate_with_agent(session, user, &mut agent, attempted).await
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (session, user, attempted);
        false
    }
}

#[cfg(any(unix, windows))]
async fn authenticate_with_agent<S>(
    session: &mut Handle<SshHandler>,
    user: &str,
    agent: &mut AgentClient<S>,
    attempted: &mut Vec<String>,
) -> bool
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin + 'static,
{
    let Ok(identities) = agent.request_identities().await else {
        return false;
    };
    if identities.is_empty() {
        return false;
    }

    attempted.push(format!("ssh-agent({} key(s))", identities.len()));
    let best_rsa_hash = session
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();

    for key in identities {
        let hash_alg = if key.algorithm().is_rsa() {
            best_rsa_hash
        } else {
            None
        };
        if let Ok(result) = session
            .authenticate_publickey_with(user, key, hash_alg, agent)
            .await
            && auth_succeeded(&result)
        {
            return true;
        }
    }

    false
}

async fn prompt_secret_nonblocking(prompt: String) -> Result<Zeroizing<String>, String> {
    tokio::task::spawn_blocking(move || rpassword::prompt_password(prompt))
        .await
        .map_err(|error| format!("password prompt task failed: {error}"))?
        .map(Zeroizing::new)
        .map_err(|error| error.to_string())
}

async fn try_publickey_auth(
    session: &mut Handle<SshHandler>,
    user: &str,
    key_path: &Path,
    passphrase: Option<Zeroizing<String>>,
    allow_passphrase_prompt: bool,
) -> Result<bool, String> {
    let key_pair = match load_secret_key(key_path, passphrase.as_deref().map(String::as_str)) {
        Ok(key) => key,
        Err(russh::keys::Error::KeyIsEncrypted)
            if passphrase.is_none() && allow_passphrase_prompt =>
        {
            let prompt = format!("Passphrase for SSH key {}: ", key_path.display());
            let entered = prompt_secret_nonblocking(prompt).await.map_err(|error| {
                format!(
                    "failed to read passphrase for SSH key {}: {error}",
                    key_path.display()
                )
            })?;
            load_secret_key(key_path, Some(entered.as_str())).map_err(|error| {
                format!(
                    "failed to load encrypted SSH private key {}: {error}",
                    key_path.display()
                )
            })?
        }
        Err(error) => {
            return Err(format!(
                "failed to load SSH private key {}: {error}",
                key_path.display()
            ));
        }
    };

    let hash_alg = if key_pair.algorithm().is_rsa() {
        session
            .best_supported_rsa_hash()
            .await
            .map_err(|error| format!("failed to query server RSA hash support: {error}"))?
            .flatten()
    } else {
        None
    };

    let auth = session
        .authenticate_publickey(
            user.to_string(),
            PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash_alg),
        )
        .await
        .map_err(|error| {
            format!(
                "publickey authentication error with {}: {error}",
                key_path.display()
            )
        })?;

    Ok(auth_succeeded(&auth))
}

fn auth_succeeded(result: &AuthResult) -> bool {
    matches!(result, AuthResult::Success)
}

pub(crate) fn expand_tilde_path(path: &Path) -> PathBuf {
    if let Some(raw) = path.to_str()
        && let Some(stripped) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = user_home_dir()
    {
        return home.join(stripped);
    }
    path.to_path_buf()
}

fn resolve_key_path(path: &Path, base_dir: &Path) -> PathBuf {
    let expanded = expand_tilde_path(path);
    if expanded != path || expanded.is_absolute() {
        expanded
    } else {
        base_dir.join(expanded)
    }
}

fn default_ssh_key_paths() -> Vec<PathBuf> {
    let Some(home) = user_home_dir() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .into_iter()
        .map(|name| ssh_dir.join(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use russh::keys::ssh_key::LineEnding;
    use russh::keys::ssh_key::rand_core::OsRng;
    use russh::keys::{Algorithm, PrivateKey, PublicKey};
    use russh::server::{self, Auth, Msg, Server as _, Session};
    use russh::{Channel, ChannelId};
    use tokio::net::{TcpListener, TcpStream};

    use super::{SshConnectOptions, connect_host};
    use crate::deploy::LinshipConfig;

    #[derive(Clone)]
    struct MockSshServer {
        expected_user: String,
        expected_password: Option<String>,
        kbd_interactive_password: Option<String>,
        expected_pubkey: Option<PublicKey>,
        allow_forwarding: bool,
    }

    impl server::Server for MockSshServer {
        type Handler = Self;

        fn new_client(&mut self, _peer_addr: Option<SocketAddr>) -> Self::Handler {
            self.clone()
        }
    }

    impl server::Handler for MockSshServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == self.expected_user && self.expected_password.as_deref() == Some(password) {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn auth_keyboard_interactive<'a>(
            &'a mut self,
            user: &str,
            _submethods: &str,
            response: Option<server::Response<'a>>,
        ) -> Result<Auth, Self::Error> {
            let Some(expected) = &self.kbd_interactive_password else {
                return Ok(Auth::reject());
            };
            if user != self.expected_user {
                return Ok(Auth::reject());
            }

            match response {
                None => Ok(Auth::Partial {
                    name: std::borrow::Cow::Borrowed("PAM"),
                    instructions: std::borrow::Cow::Borrowed(""),
                    prompts: std::borrow::Cow::Borrowed(&[(
                        std::borrow::Cow::Borrowed("Password: "),
                        false,
                    )]),
                }),
                Some(mut resp) => {
                    let entered = resp
                        .next()
                        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
                    if entered.as_deref() == Some(expected.as_str()) {
                        Ok(Auth::Accept)
                    } else {
                        Ok(Auth::reject())
                    }
                }
            }
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            public_key: &PublicKey,
        ) -> Result<Auth, Self::Error> {
            if user == self.expected_user
                && self
                    .expected_pubkey
                    .as_ref()
                    .is_some_and(|expected| expected.key_data() == public_key.key_data())
            {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            if !self.allow_forwarding {
                return Ok(false);
            }

            let target_addr = format!("{host_to_connect}:{port_to_connect}");
            let Ok(mut upstream) = TcpStream::connect(target_addr).await else {
                return Ok(false);
            };

            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
            });

            Ok(true)
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<Msg>,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            Ok(true)
        }

        async fn exec_request(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            let cmd = String::from_utf8_lossy(data);
            session.channel_success(channel)?;
            if cmd.contains("fail-cmd") {
                session.extended_data(channel, 1, russh::CryptoVec::from_slice(b"boom\n"))?;
                session.exit_status_request(channel, 42)?;
            } else {
                session.data(
                    channel,
                    russh::CryptoVec::from_slice(format!("ran:{cmd}\n").as_bytes()),
                )?;
                session.exit_status_request(channel, 0)?;
            }
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
    }

    async fn spawn_mock_server(handler: MockSshServer) -> u16 {
        let host_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            ..server::Config::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let mut server = handler;
            let _ = server.run_on_socket(config, &listener).await;
        });

        port
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linship-ssh-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn connects_directly_with_password_and_persists_known_host() {
        let dir = temp_dir("direct-pw");
        let kh_path = dir.join("known_hosts");

        let port = spawn_mock_server(MockSshServer {
            expected_user: "deploy".to_string(),
            expected_password: Some("s3cr3t".to_string()),
            kbd_interactive_password: None,
            expected_pubkey: None,
            allow_forwarding: false,
        })
        .await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "deploy"
password = "s3cr3t"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path.clone()),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        let conn = connect_host(&config, "target", &options).await.unwrap();
        conn.close().await.unwrap();

        // Second connection succeeds under strict checking using the learned host key
        let strict_config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "deploy"
password = "s3cr3t"
host_key_checking = "strict"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let conn2 = connect_host(&strict_config, "target", &options)
            .await
            .unwrap();
        conn2.close().await.unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn connects_directly_with_public_key_file() {
        let dir = temp_dir("direct-key");
        let kh_path = dir.join("known_hosts");
        let client_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let key_path = dir.join("id_ed25519");
        fs::write(
            &key_path,
            client_key.to_openssh(LineEnding::LF).unwrap().as_str(),
        )
        .unwrap();

        let port = spawn_mock_server(MockSshServer {
            expected_user: "ops".to_string(),
            expected_password: None,
            kbd_interactive_password: None,
            expected_pubkey: Some(client_key.public_key().clone()),
            allow_forwarding: false,
        })
        .await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "ops"
identity_file = "id_ed25519"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        let conn = connect_host(&config, "target", &options).await.unwrap();
        conn.close().await.unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tunnels_through_two_jump_hosts_mixing_password_and_key_auth() {
        let dir = temp_dir("two-hop");
        let kh_path = dir.join("known_hosts");
        let jump_b_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let key_path = dir.join("jump_b_ed25519");
        fs::write(
            &key_path,
            jump_b_key.to_openssh(LineEnding::LF).unwrap().as_str(),
        )
        .unwrap();

        let jump_a_port = spawn_mock_server(MockSshServer {
            expected_user: "jumpa".to_string(),
            expected_password: Some("pass-a".to_string()),
            kbd_interactive_password: None,
            expected_pubkey: None,
            allow_forwarding: true,
        })
        .await;

        let jump_b_port = spawn_mock_server(MockSshServer {
            expected_user: "jumpb".to_string(),
            expected_password: None,
            kbd_interactive_password: None,
            expected_pubkey: Some(jump_b_key.public_key().clone()),
            allow_forwarding: true,
        })
        .await;

        let target_port = spawn_mock_server(MockSshServer {
            expected_user: "deploy".to_string(),
            expected_password: Some("pass-target".to_string()),
            kbd_interactive_password: None,
            expected_pubkey: None,
            allow_forwarding: false,
        })
        .await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.jump-a]
host = "127.0.0.1"
port = {jump_a_port}
user = "jumpa"
password = "pass-a"

[hosts.jump-b]
host = "127.0.0.1"
port = {jump_b_port}
user = "jumpb"
identity_file = "jump_b_ed25519"
proxy_jump = "jump-a"

[hosts.target]
host = "127.0.0.1"
port = {target_port}
user = "deploy"
password = "pass-target"
proxy_jump = "jump-b"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        let conn = connect_host(&config, "target", &options).await.unwrap();
        assert_eq!(conn.jump_sessions.len(), 2);
        conn.close().await.unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn falls_back_to_keyboard_interactive_when_password_auth_is_rejected() {
        let dir = temp_dir("kbd-interactive");
        let kh_path = dir.join("known_hosts");

        let port = spawn_mock_server(MockSshServer {
            expected_user: "pamuser".to_string(),
            expected_password: None,
            kbd_interactive_password: Some("pam-secret".to_string()),
            expected_pubkey: None,
            allow_forwarding: false,
        })
        .await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.pam]
host = "127.0.0.1"
port = {port}
user = "pamuser"
password = "pam-secret"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        let conn = connect_host(&config, "pam", &options).await.unwrap();
        conn.close().await.unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn handles_encrypted_private_key_with_and_without_passphrase() {
        let dir = temp_dir("encrypted-key");
        let kh_path = dir.join("known_hosts");
        let raw_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let pubkey = raw_key.public_key().clone();
        let encrypted_key = raw_key.encrypt(&mut OsRng, "my-key-passphrase").unwrap();
        let key_path = dir.join("id_ed25519_enc");
        fs::write(
            &key_path,
            encrypted_key.to_openssh(LineEnding::LF).unwrap().as_str(),
        )
        .unwrap();

        let port = spawn_mock_server(MockSshServer {
            expected_user: "ops".to_string(),
            expected_password: None,
            kbd_interactive_password: None,
            expected_pubkey: Some(pubkey),
            allow_forwarding: false,
        })
        .await;

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        // Without passphrase_env and with interactive_password disabled, loading fails cleanly
        let no_pass_cfg = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "ops"
identity_file = "id_ed25519_enc"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();
        let err = connect_host(&no_pass_cfg, "target", &options)
            .await
            .err()
            .expect("expected encrypted key failure without passphrase");
        assert!(err.contains("failed to load SSH private key"));

        // With passphrase_env set, authentication succeeds
        let env_var = format!("LINSHIP_TEST_KEY_PASS_{}", std::process::id());
        // SAFETY: unique test-scoped env var name containing PID
        unsafe {
            std::env::set_var(&env_var, "my-key-passphrase");
        }
        let with_pass_cfg = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "ops"
identity_file = "id_ed25519_enc"
passphrase_env = "{env_var}"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let conn = connect_host(&with_pass_cfg, "target", &options)
            .await
            .unwrap();
        conn.close().await.unwrap();

        unsafe {
            std::env::remove_var(&env_var);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn executes_remote_commands_and_checks_exit_status() {
        let dir = temp_dir("remote-exec");
        let kh_path = dir.join("known_hosts");

        let port = spawn_mock_server(MockSshServer {
            expected_user: "deploy".to_string(),
            expected_password: Some("pw".to_string()),
            kbd_interactive_password: None,
            expected_pubkey: None,
            allow_forwarding: false,
        })
        .await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.target]
host = "127.0.0.1"
port = {port}
user = "deploy"
password = "pw"
host_key_checking = "accept-new"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        let options = SshConnectOptions {
            known_hosts_path: Some(kh_path),
            interactive_password: false,
            use_ssh_agent: false,
            ..SshConnectOptions::default()
        };

        let conn = connect_host(&config, "target", &options).await.unwrap();
        let ok_out = conn.exec_checked("echo hello", false).await.unwrap();
        assert_eq!(ok_out.exit_status, 0);
        assert_eq!(ok_out.stdout.trim(), "ran:echo hello");

        let err = conn.exec_checked("fail-cmd", false).await.unwrap_err();
        assert!(err.contains("status 42"));
        assert!(err.contains("boom"));

        conn.close().await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
