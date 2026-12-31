use std::env;
use std::path::{Path, PathBuf};

use russh::keys::known_hosts::{check_known_hosts_path, learn_known_hosts_path};
use russh::keys::{HashAlg, PublicKey};

use crate::deploy::HostKeyPolicy;

pub fn default_known_hosts_path() -> Result<PathBuf, String> {
    user_home_dir()
        .map(|home| home.join(".ssh").join("known_hosts"))
        .ok_or_else(|| {
            "unable to determine home directory for ~/.ssh/known_hosts; set HOME or USERPROFILE"
                .to_string()
        })
}

pub(crate) fn user_home_dir() -> Option<PathBuf> {
    for var in ["HOME", "USERPROFILE"] {
        if let Some(value) = env::var_os(var)
            && !value.is_empty()
        {
            return Some(PathBuf::from(value));
        }
    }
    None
}

pub fn verify_host_key(
    host: &str,
    port: u16,
    pubkey: &PublicKey,
    policy: HostKeyPolicy,
    known_hosts_path: &Path,
) -> Result<(), String> {
    if policy == HostKeyPolicy::Insecure {
        return Ok(());
    }

    let fingerprint = pubkey.fingerprint(HashAlg::Sha256);

    match check_known_hosts_path(host, port, pubkey, known_hosts_path) {
        Ok(true) => Ok(()),
        Ok(false) => match policy {
            HostKeyPolicy::Strict => Err(format!(
                "unknown SSH host key for {host}:{port} ({fingerprint}); not present in {} and host_key_checking is `strict`",
                known_hosts_path.display()
            )),
            HostKeyPolicy::AcceptNew => {
                learn_known_hosts_path(host, port, pubkey, known_hosts_path).map_err(|error| {
                    format!(
                        "failed to persist host key for {host}:{port} to {}: {error}",
                        known_hosts_path.display()
                    )
                })?;
                eprintln!(
                    "linship: permanently added '{host}:{port}' ({fingerprint}) to {}",
                    known_hosts_path.display()
                );
                Ok(())
            }
            HostKeyPolicy::Insecure => Ok(()),
        },
        Err(russh::keys::Error::KeyChanged { line }) => Err(format!(
            "REMOTE HOST IDENTIFICATION HAS CHANGED for {host}:{port} (fingerprint {fingerprint}, conflicting entry at {}:line {line}). Possible MITM attack; refusing connection.",
            known_hosts_path.display()
        )),
        Err(error) => Err(format!(
            "failed to verify SSH host key for {host}:{port} against {}: {error}",
            known_hosts_path.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use russh::keys::parse_public_key_base64;

    use super::{HostKeyPolicy, verify_host_key};

    const KEY_A_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
    const KEY_B_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G2sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X";

    fn temp_known_hosts(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linship-kh-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("known_hosts")
    }

    #[test]
    fn strict_rejects_unknown_and_accepts_known_key() {
        let path = temp_known_hosts("strict");
        let key_a = parse_public_key_base64(KEY_A_B64).unwrap();

        let err = verify_host_key("example.internal", 22, &key_a, HostKeyPolicy::Strict, &path)
            .unwrap_err();
        assert!(err.contains("unknown SSH host key"));

        verify_host_key(
            "example.internal",
            22,
            &key_a,
            HostKeyPolicy::AcceptNew,
            &path,
        )
        .unwrap();

        verify_host_key("example.internal", 22, &key_a, HostKeyPolicy::Strict, &path).unwrap();

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn rejects_mismatched_key_under_strict_and_accept_new() {
        let path = temp_known_hosts("mismatch");
        let key_a = parse_public_key_base64(KEY_A_B64).unwrap();
        let key_b = parse_public_key_base64(KEY_B_B64).unwrap();

        verify_host_key("prod.local", 2222, &key_a, HostKeyPolicy::AcceptNew, &path).unwrap();

        let err_strict =
            verify_host_key("prod.local", 2222, &key_b, HostKeyPolicy::Strict, &path).unwrap_err();
        assert!(err_strict.contains("REMOTE HOST IDENTIFICATION HAS CHANGED"));

        let err_accept_new =
            verify_host_key("prod.local", 2222, &key_b, HostKeyPolicy::AcceptNew, &path)
                .unwrap_err();
        assert!(err_accept_new.contains("REMOTE HOST IDENTIFICATION HAS CHANGED"));

        // Explicit insecure opt-in allows connecting even on mismatch
        verify_host_key("prod.local", 2222, &key_b, HostKeyPolicy::Insecure, &path).unwrap();

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
